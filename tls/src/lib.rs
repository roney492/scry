//! TLS for Scry, from rustls. Rattle keeps the socket, the address checks and all of HTTP. This only
//! carries bytes over a socket that is already connected to an address that was checked.
//!
//! Every error is one of the fixed messages here, so no text that a server chose reaches the caller.

// Only taking a socket by its number needs `unsafe`, and Windows does not.
#![cfg_attr(windows, forbid(unsafe_code))]

use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::ring::kx_group;
use rustls::crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore, SignatureScheme};

const SLOW: &str = "the server is too slow";
const FAILED: &str = "the TLS exchange failed";

pub struct Tls {
    open: Option<(ClientConnection, TcpStream)>,
    error: &'static str,
}

/// What went wrong, in our own words.
fn describe(error: &io::Error) -> &'static str {
    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
        return SLOW;
    }
    match error.get_ref().and_then(|inner| inner.downcast_ref::<rustls::Error>()) {
        Some(rustls::Error::InvalidCertificate(why)) => match why {
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => "the certificate has expired",
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
                "the certificate is for another name"
            }
            CertificateError::UnknownIssuer => "the certificate is not from a trusted authority",
            _ => "the certificate is not valid",
        },
        _ => FAILED,
    }
}

/// How long is left until `until`, never zero, which a socket would take to mean no limit.
fn left(until: Instant) -> io::Result<Duration> {
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() { Err(ErrorKind::TimedOut.into()) } else { Ok(left) }
}

fn flush(conn: &mut ClientConnection, socket: &mut TcpStream, until: Instant) -> io::Result<()> {
    while conn.wants_write() {
        socket.set_write_timeout(Some(left(until)?))?;
        conn.write_tls(socket)?;
    }
    Ok(())
}

/// Reads once from the socket. Zero means that the server closed it.
fn fill(conn: &mut ClientConnection, socket: &mut TcpStream, until: Instant) -> io::Result<usize> {
    socket.set_read_timeout(Some(left(until)?))?;
    let count = conn.read_tls(socket)?;
    if let Err(error) = conn.process_new_packets() {
        // Tell the server why, if it is still listening.
        let _ = flush(conn, socket, until);
        return Err(io::Error::new(ErrorKind::InvalidData, error));
    }
    Ok(count)
}

/// Adds the roots that Windows trusts for servers, such as that of a company's own proxy. One that
/// Windows also lists as refused is left out, and all of them are if that list cannot be read.
// ponytail: Windows can also stop trusting a root from a certain date on, which this does not see.
#[cfg(windows)]
fn add_windows_roots(roots: &mut RootCertStore) {
    use schannel::cert_context::{CertContext, ValidUses};
    use schannel::cert_store::CertStore;

    let is_for_servers = |root: &CertContext| match root.valid_uses() {
        Ok(ValidUses::All) => true,
        Ok(ValidUses::Oids(uses)) => uses.iter().any(|usage| usage == "1.3.6.1.5.5.7.3.1"),
        Err(_) => false,
    };
    let list = CertStore::open_current_user;
    let (Ok(trusted), Ok(refused)) = (list("Root"), list("Disallowed")) else { return };
    let refused: Vec<_> = refused.certs().collect();
    for root in trusted.certs() {
        if is_for_servers(&root) && root.is_time_valid().unwrap_or(false) && !refused.contains(&root) {
            // One that rustls cannot read is of no use, and no reason to do without the others.
            let _ = roots.add(CertificateDer::from(root.to_der()));
        }
    }
}

/// Adds the roots that this system trusts for servers, such as that of a company's own proxy: the
/// list that its other programs read, which only root can change. The first one found is used. One
/// that is missing or cannot be read adds nothing, and is no error.
#[cfg(not(windows))]
fn add_system_roots(roots: &mut RootCertStore) {
    const LISTS: [&str; 4] = [
        "/etc/ssl/certs/ca-certificates.crt", // Debian, Ubuntu, Arch
        "/etc/pki/tls/certs/ca-bundle.crt",   // Fedora, RHEL
        "/etc/ssl/ca-bundle.pem",             // openSUSE
        "/etc/ssl/cert.pem",                  // Alpine
    ];
    let Some(list) = LISTS.iter().find_map(|path| std::fs::read(path).ok()) else { return };
    // One that rustls cannot read is of no use, and no reason to do without the others.
    for certificate in CertificateDer::pem_slice_iter(&list).flatten() {
        let _ = roots.add(certificate);
    }
}

/// The text of a certificate file, as the PEM reader takes it. Windows editors may put a byte order mark
/// before it, and Windows PowerShell writes UTF-16.
fn pem_text(path: &str) -> std::io::Result<Vec<u8>> {
    let bytes = std::fs::read(path)?;
    if let Some(wide) = bytes.strip_prefix(&[0xff, 0xfe]) {
        let wide: Vec<u16> = wide.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        return Ok(String::from_utf16_lossy(&wide).into_bytes());
    }
    Ok(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes).to_vec())
}

/// Takes any certificate, for --insecure. The server still has to hold the key of the one that it shows.
#[derive(Debug)]
struct NoCheck(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for NoCheck {
    fn verify_server_cert(
        &self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self, message: &[u8], certificate: &CertificateDer<'_>, signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, certificate, signed, &self.0)
    }

    fn verify_tls13_signature(
        &self, message: &[u8], certificate: &CertificateDer<'_>, signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, certificate, signed, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

/// The settings that `config` made last, and for which `ca_file`. Reading the lists of roots takes longer
/// than the rest of a connection, and a page may take many. Connections that share their settings also
/// share sessions, which rustls keeps for each server name: a later one to the same name takes up the
/// session of one whose certificate was checked.
fn shared_config(ca_file: &str, insecure: bool) -> Result<Arc<ClientConfig>, &'static str> {
    static LAST: Mutex<Option<(String, bool, Arc<ClientConfig>)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    // A session that was made without a check is never taken up where one is due.
    if let Some((_, _, config)) = last.as_ref().filter(|(file, unchecked, _)| file == ca_file && *unchecked == insecure) {
        return Ok(config.clone());
    }
    let config = Arc::new(config(ca_file, insecure)?);
    *last = Some((ca_file.to_string(), insecure, config.clone()));
    Ok(config)
}

// ponytail: ring, which lacks post-quantum key exchange. aws-lc-rs has it but takes more to build.
#[allow(deprecated)]
fn config(ca_file: &str, insecure: bool) -> Result<ClientConfig, &'static str> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[cfg(windows)]
    add_windows_roots(&mut roots);
    #[cfg(not(windows))]
    add_system_roots(&mut roots);
    if !ca_file.is_empty() {
        let unreadable = "cannot read the certificate file";
        let built_in = roots.len();
        for certificate in CertificateDer::pem_slice_iter(&pem_text(ca_file).map_err(|_| unreadable)?) {
            roots.add(certificate.map_err(|_| unreadable)?).map_err(|_| unreadable)?;
        }
        if roots.len() == built_in {
            return Err("the certificate file holds no certificate");
        }
    }
    // X25519 first: it is what most servers want. With another first, they ask for a second
    // greeting, which costs a round trip on every connection.
    let mut provider = rustls::crypto::ring::default_provider();
    provider.kx_groups = vec![kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1];
    let algorithms = provider.signature_verification_algorithms;
    let builder = ClientConfig::builder_with_provider(Arc::new(provider)).with_safe_default_protocol_versions().map_err(|_| FAILED)?;
    if insecure {
        return Ok(builder.dangerous().with_custom_certificate_verifier(Arc::new(NoCheck(algorithms))).with_no_client_auth());
    }
    Ok(builder.with_root_certificates(roots).with_no_client_auth())
}

fn handshake(
    mut socket: TcpStream, host: &str, ca_file: &str, insecure: bool, until: Instant,
) -> Result<(ClientConnection, TcpStream), &'static str> {
    // Without this the request waits for the server to acknowledge the end of the handshake.
    let _ = socket.set_nodelay(true);
    let name = ServerName::try_from(host.to_string()).map_err(|_| "the host name is not valid for TLS")?;
    let mut conn = ClientConnection::new(shared_config(ca_file, insecure)?, name).map_err(|_| FAILED)?;
    while conn.is_handshaking() {
        flush(&mut conn, &mut socket, until).map_err(|e| describe(&e))?;
        if conn.is_handshaking() && fill(&mut conn, &mut socket, until).map_err(|e| describe(&e))? == 0 {
            return Err(FAILED);
        }
    }
    flush(&mut conn, &mut socket, until).map_err(|e| describe(&e))?;
    Ok((conn, socket))
}

/// Starts TLS on the connected `socket` with the server called `host`, within `millis`.
/// `ca_file` names a PEM file of further certificates to trust, or is empty. With `insecure` the
/// server's certificate is not checked. The socket is copied, so the caller still owns and closes its
/// own. Ask `is_open` whether it worked.
pub fn open_socket(socket: &TcpStream, host: &str, ca_file: &str, insecure: bool, millis: u64) -> Tls {
    start(socket.try_clone(), host, ca_file, insecure, millis)
}

/// `open_socket`, on the socket with the number `fd`.
#[cfg(not(windows))]
pub fn open(fd: i32, host: &str, ca_file: &str, insecure: bool, millis: u64) -> Tls {
    // SAFETY: the caller holds the socket open for this call, and it is copied before it returns.
    let socket = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) }.try_clone_to_owned();
    start(socket.map(TcpStream::from), host, ca_file, insecure, millis)
}

fn start(copy: io::Result<TcpStream>, host: &str, ca_file: &str, insecure: bool, millis: u64) -> Tls {
    let until = Instant::now() + Duration::from_millis(millis);
    match copy.map_err(|_| FAILED).and_then(|socket| handshake(socket, host, ca_file, insecure, until)) {
        Ok(open) => Tls { open: Some(open), error: "" },
        Err(error) => Tls { open: None, error },
    }
}

pub fn is_open(tls: &Tls) -> bool {
    tls.open.is_some()
}

/// Why `open`, `send` or `receive` failed.
pub fn error(tls: &Tls) -> &str {
    tls.error
}

pub fn send(tls: &mut Tls, data: &[u8], millis: u64) -> bool {
    let Some((conn, socket)) = &mut tls.open else { return false };
    let until = Instant::now() + Duration::from_millis(millis);
    let sent = conn.writer().write_all(data).and_then(|()| flush(conn, socket, until));
    match sent {
        Ok(()) => true,
        Err(error) => {
            tls.error = describe(&error);
            false
        }
    }
}

/// Some of what the server sent. Returns the count, 0 when it ended properly, -1 on an error,
/// and -2 when the connection closed without TLS saying that it was the end.
pub fn receive(tls: &mut Tls, into: &mut [u8], millis: u64) -> i64 {
    let Some((conn, socket)) = &mut tls.open else { return -1 };
    let until = Instant::now() + Duration::from_millis(millis);
    let mut closed = false;
    loop {
        match conn.reader().read(into) {
            Ok(count) => return count as i64,
            Err(error) if error.kind() == ErrorKind::UnexpectedEof => return -2,
            Err(error) if error.kind() == ErrorKind::WouldBlock && !closed => {}
            Err(_) => return -2,
        }
        match flush(conn, socket, until).and_then(|()| fill(conn, socket, until)) {
            Ok(count) => closed = count == 0,
            Err(error) => {
                tls.error = describe(&error);
                return -1;
            }
        }
    }
}

/// Whether nothing is left of what the server sent, and it has not said that this was the end. What
/// still waits in the socket is for the caller to look for.
pub fn is_read(tls: &Tls) -> bool {
    tls.open.as_ref().is_some_and(|(conn, _)| conn.wants_read())
}

/// Fills `bytes` from the system's random source.
#[allow(deprecated)]
pub fn random(bytes: &mut [u8]) -> io::Result<()> {
    rustls::crypto::ring::default_provider().secure_random.fill(bytes).map_err(|_| ErrorKind::Other.into())
}
