//! A connection to a server, plain or under TLS. TLS is rustls, in `../tls/src/lib.rs`. Its functions
//! carry no contract here, so a verdict takes it on trust that they are safe to call.

use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

// Rattle calls the TLS crate through `conn/tls.rt`, and names the socket by its number, as Rattle's
// sockets are not that crate's. With the feature "cargo", rustc compiles this file, and uses the crate itself.
#[cfg(not(feature = "cargo"))]
mod tls;
#[cfg(feature = "cargo")]
use scry_tls as tls;
#[cfg(feature = "cargo")]
use tls::open_socket as open;
#[cfg(any(target_os = "linux", windows))]
use tls::is_read;
use tls::{Tls, error, is_open, receive, send};

#[cfg(not(feature = "cargo"))]
fn open(socket: &TcpStream, host: &str, ca_file: &str, insecure: bool, millis: u64) -> Tls {
    tls::open(std::os::fd::AsRawFd::as_raw_fd(socket), host, ca_file, insecure, millis)
}

const SLOW: &str = "the server is too slow";

pub struct Conn {
    socket: TcpStream,
    tls: Option<Tls>,
    /// How many more bytes may come, over all connections that share this. No limit without it.
    allowance: Option<Arc<AtomicI64>>,
    /// Whether the server has said anything since the last request.
    heard: bool,
    /// Whether it closed the connection instead.
    gone: bool,
}

/// What one read gave.
pub enum Received {
    Bytes(usize),
    End,
    /// The connection closed without TLS saying so, and something may be missing.
    Abrupt,
}

fn millis(left: Duration) -> u64 {
    left.as_millis() as u64
}

impl Conn {
    /// Starts TLS on `socket` if `https`, checking the certificate against `host`, unless `insecure`.
    pub fn new(
        socket: TcpStream, https: bool, host: &str, ca_file: &str, insecure: bool, allowance: Option<Arc<AtomicI64>>, left: Duration,
    ) -> Result<Conn, String> {
        let tls = if https {
            let tls = open(&socket, host, ca_file, insecure, millis(left));
            if !is_open(&tls) {
                return Err(format!("cannot connect securely: {}", error(&tls)));
            }
            Some(tls)
        } else {
            None
        };
        Ok(Conn { socket, tls, allowance, heard: false, gone: false })
    }

    /// Whether the connection can take another request: it is open, and nothing has come since the last
    /// reply ended. What no request asked for would be taken for the next reply.
    #[cfg(any(target_os = "linux", windows))]
    pub fn is_quiet(&self) -> bool {
        if self.tls.as_ref().is_some_and(|tls| !is_read(tls)) || self.socket.set_nonblocking(true).is_err() {
            return false;
        }
        let waiting = self.socket.peek(&mut [0]);
        self.socket.set_nonblocking(false).is_ok() && matches!(waiting, Err(e) if e.kind() == ErrorKind::WouldBlock)
    }

    /// Whether the last request failed because the server closed the connection without a word, as it may
    /// one that it had kept open. Then it has most likely not looked at the request.
    #[cfg(any(target_os = "linux", windows))]
    pub fn is_gone(&self) -> bool {
        self.gone
    }

    pub fn send(&mut self, data: &[u8], left: Duration) -> Result<(), String> {
        (self.heard, self.gone) = (false, false);
        let sent = self.write(data, left);
        self.gone = matches!(&sent, Err(why) if !why.ends_with(SLOW));
        sent
    }

    pub fn receive(&mut self, into: &mut [u8], left: Duration) -> Result<Received, String> {
        let received = self.read(into, left);
        match &received {
            Ok(Received::Bytes(count)) => {
                self.heard = true;
                let count = *count as i64;
                if self.allowance.as_ref().is_some_and(|left| left.fetch_sub(count, Ordering::SeqCst) < count) {
                    return Err("the replies are too long".to_string());
                }
            }
            Err(why) if why.ends_with(SLOW) => {}
            _ => self.gone = !self.heard,
        }
        received
    }

    fn write(&mut self, data: &[u8], left: Duration) -> Result<(), String> {
        if let Some(tls) = &mut self.tls {
            if !send(tls, data, millis(left)) {
                return Err(format!("cannot send: {}", error(tls)));
            }
            return Ok(());
        }
        self.socket.set_write_timeout(Some(left)).map_err(|e| e.to_string())?;
        self.socket.write_all(data).map_err(|e| format!("cannot send: {e}"))
    }

    fn read(&mut self, into: &mut [u8], left: Duration) -> Result<Received, String> {
        if let Some(tls) = &mut self.tls {
            return match receive(tls, into, millis(left)) {
                0 => Ok(Received::End),
                -2 => Ok(Received::Abrupt),
                count if count > 0 => Ok(Received::Bytes(count as usize)),
                _ => Err(format!("cannot read: {}", error(tls))),
            };
        }
        self.socket.set_read_timeout(Some(left)).map_err(|e| e.to_string())?;
        match self.socket.read(into) {
            Ok(0) => Ok(Received::End),
            Ok(count) => Ok(Received::Bytes(count)),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                Err(SLOW.to_string())
            }
            Err(e) => Err(format!("cannot read: {e}")),
        }
    }
}
