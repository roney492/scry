//! Scry: fetch a page over HTTP or HTTPS and print its text, with links numbered. With --do it also acts
//! on the page: it fills forms, clicks, signs in, and prints where that led.
//!
//! `scry [flags] URL`, with the flags that `USAGE` names.
//!
//! Not here yet: gzip, and a real HTML parser without --js.

mod conn;
mod entities;
mod forms;
#[cfg(any(target_os = "linux", windows))]
mod js;
mod seams;
mod web;

use std::env::VarError;
use std::io::{self, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use conn::{Conn, Received};

const USAGE: &str = "usage: scry [--js] [--do STEP]... [--session FILE] [--allow ORIGIN]... [--allow-private] [--insecure] [--links] [--log] [--meta] [--from N] [--max N] [--find TEXT] [--fail] [--expect TEXT] [--download DIR] [--save FILE] [--ca-file PEM] http[s]://host/path
steps: click TEXT | fill FIELD=VALUE | press Enter | upload FIELD=PATH | open URL | wait TEXT";
/// The most that is read of one reply, without and with --download.
const MAX_REPLY: u64 = 4 << 20;
const MAX_DOWNLOAD: u64 = 32 << 20;
static MOST_REPLY: AtomicU64 = AtomicU64::new(MAX_REPLY);
/// The largest file that a step uploads.
const MAX_UPLOAD: u64 = 16 << 20;
const MAX_STEPS: usize = 50;
/// The most bytes of what came of the steps, and of the --log lines, in one call.
const MAX_RESULTS: usize = 2500;
const MAX_LOG: usize = 4000;
const MAX_HEADERS: usize = 64 << 10;
/// Characters of page text in one call, unless `--max` asks for another number.
const MAX_TEXT: usize = 4000;
/// The most that `--max` may ask for.
const MOST_TEXT: usize = 20000;
/// Bytes of page text, and of text and links together, in one call. Claude Code shows only the start
/// of an output of more than 30,000 bytes, and there are up to two URLs and a few notes besides.
const MAX_TEXT_BYTES: usize = 21_000;
const MAX_BYTES: usize = 25_000;
const LEAST_TEXT: usize = 100;
/// How much of the page before a `--find` match is printed with it.
const BEFORE_MATCH: usize = 200;
const MAX_LINK_LIST: usize = 4000;
/// How many of the later places of a `--find` text are named.
const MAX_PLACES: usize = 5;
/// A page with scripts and fewer characters than this is most likely written by them.
const LITTLE_TEXT: usize = 300;
/// A list in a page's header with more links than this is a menu.
const MENU_LINKS: usize = 10;
/// How many <nav>, <header> and lists in it may be open. What is deeper is no menu.
const MAX_OPEN: usize = 64;
const MAX_URL: usize = 7000;
/// A longer link is left out of the text.
const MAX_LINK: usize = 2048;
/// How much of a server's own words an error message repeats.
const MAX_QUOTE: usize = 200;
/// The longest line that may say how long a chunk is.
const MAX_CHUNK_LINE: usize = 1024;
const MAX_REDIRECTS: u32 = 5;
/// The longest wait for one connection or read, and for everything together.
const STEP_SECS: u64 = 10;
const TOTAL_SECS: u64 = 30;
/// With steps to take, or a session: an app is slower to use than a page is to read.
const APP_SECS: u64 = 90;
static TOTAL: AtomicU64 = AtomicU64::new(TOTAL_SECS);
const AGENT: &str = "scry/0.3.3 (+https://github.com/cdmx-in/scry)";

struct Page {
    status: u32,
    /// Where the page came from in the end, which a server may have chosen.
    url: String,
    body: String,
    /// Any other text is shown as it was sent.
    is_html: bool,
    /// The server sent less than it promised, or more than is read.
    cut: bool,
    #[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
    home: Option<Home>,
    /// Whether the certificate went unchecked.
    unchecked: bool,
}

/// The one address that a page's scripts may reach though Scry refuses it: the one that the page itself
/// came from, when --allow-private was needed for that.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
#[derive(Clone)]
struct Home {
    https: bool,
    authority: String,
    address: SocketAddr,
}

/// A scheme with a host and a port.
#[derive(Clone, Default)]
struct Origin {
    https: bool,
    authority: String,
}

/// Whether `next` is the site that was typed: with or without "www.", or over https where http was typed.
/// A redirect to anywhere else gets nothing of what the user meant for the typed one.
fn same_site(typed: &Origin, next: &Origin) -> bool {
    let parts = |origin: &Origin| {
        let lower = origin.authority.to_ascii_lowercase();
        let (name, port) = lower.rsplit_once(':').unwrap_or((lower.as_str(), ""));
        (name.strip_prefix("www.").unwrap_or(name).to_string(), port.to_string())
    };
    let ((name, port), (next_name, next_port)) = (parts(typed), parts(next));
    let upgraded = !typed.https && next.https && port == "80" && next_port == "443";
    name == next_name && ((typed.https == next.https && port == next_port) || upgraded)
}

/// One step of --do.
struct Step {
    kind: String,
    target: String,
    /// What to fill in, or the bytes of the file to upload.
    value: Vec<u8>,
    name: String,
    mime: String,
}

/// What the flags say about using a page, and what is kept while doing so.
#[derive(Default)]
struct Session {
    /// With --do or --session.
    app: bool,
    jar: web::Jar,
    /// The origin that was typed, and those of --allow.
    typed: Origin,
    allow: Vec<Origin>,
    insecure: bool,
    /// The folder for the files that a page hands out, or empty.
    download: String,
    steps: Vec<Step>,
    /// How many files the page has handed out, and their bytes.
    downloads: u32,
    downloaded: u64,
}

impl Session {
    /// Whether the user named this origin: they typed it, or gave it to --allow.
    fn is_named(&self, origin: &Origin) -> bool {
        let listed = |allowed: &Origin| allowed.https == origin.https && allowed.authority.eq_ignore_ascii_case(&origin.authority);
        same_site(&self.typed, origin) || self.allow.iter().any(listed)
    }
}

/// How long everything may take.
fn total_secs() -> u64 {
    TOTAL.load(Ordering::Relaxed)
}

/// What became of the page's scripts.
struct Scripts {
    /// Whether the text is what they made of the page.
    ran: bool,
    /// In Scry's own words, with nothing in it that is from the page. Empty without --js.
    note: String,
    /// Where one wanted to go instead, or nothing. This is from the page.
    goes: String,
    /// The address that the page shows after the steps, or nothing. This is from the page.
    at: String,
    /// What came of the steps and of what the page handed out, and the --log lines. Partly from the page.
    results: String,
    log: String,
    /// The page to be opened in a browser.
    snapshot: String,
    /// The number of the step that could not be done, or 0.
    failed: u32,
}

struct View {
    text: String,
    links: Vec<String>,
    has_script: bool,
    /// What `<base href>` says, or nothing.
    base: String,
    /// Where in `text` the part starts that the URL names after its "#".
    anchor: Option<usize>,
    /// Which parts of `text` are menus, or stand before the main part. Each starts and ends with a line.
    menus: Vec<(usize, usize)>,
    /// What the page says about itself, as `metadata` names it.
    meta: Vec<(&'static str, String)>,
}

impl View {
    fn new() -> Self {
        let (text, base) = (String::new(), String::new());
        View { text, links: Vec::new(), has_script: false, base, anchor: None, menus: Vec::new(), meta: Vec::new() }
    }

    /// Counts the text from `start` on as a menu.
    fn leave_out(&mut self, start: usize) {
        while self.menus.last().is_some_and(|&(inner, _)| inner >= start) {
            self.menus.pop();
        }
        if start < self.text.len() {
            self.menus.push((start, self.text.len()));
        }
    }
}

/// What is open in the page while `render` reads it.
struct Open {
    /// The number of the link, and where its text starts.
    link: Option<(usize, usize)>,
    /// For each <svg> and <template>, how much text and how many links came before it, and the style
    /// there. What is inside is taken back when it closes, so one that never closes hides nothing.
    hidden: Vec<(usize, usize, Style)>,
    /// Where the text of the table cell starts.
    cell: Option<usize>,
    /// Each <nav>, <header> and list in one: where it starts, and how many links came before it.
    blocks: Vec<(String, usize, usize)>,
    select: Option<forms::Select>,
    seams: seams::Seams,
    /// Where the text after the first title starts.
    after_title: Option<usize>,
}

/// How the white space of a page counts: collapsed, kept as in `<pre>`, or kept in text that is not
/// HTML, where nothing is a link either.
#[derive(Clone, Copy, PartialEq)]
enum Style {
    Flow,
    Pre,
    Plain,
}

/// Only addresses on the public internet. Anything else could reach this machine or its network.
fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let [first, second, third, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || first == 0
                || first >= 224
                || (first == 100 && second & 0xc0 == 64)
                || (first == 192 && second == 0 && third == 0)
                || (first == 198 && second & 0xfe == 18)
                // Documentation and relay ranges.
                || matches!([first, second, third], [192, 0, 2] | [198, 51, 100] | [203, 0, 113] | [192, 88, 99])
                // Azure's address for its own services inside a virtual machine.
                || v4.octets() == [168, 63, 129, 16])
        }
        // Global unicast, without the ranges in it that carry an IPv4 address inside (6to4, Teredo)
        // or are kept for documentation.
        IpAddr::V6(v6) => {
            let [a, b, ..] = v6.segments();
            a & 0xe000 == 0x2000
                && a != 0x2002
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
                && !(a == 0x3fff && b < 0x1000)
        }
    }
}

/// The parts of a URL that fetching it needs.
struct Target {
    https: bool,
    /// `host:port`, to resolve.
    authority: String,
    /// The host alone, without brackets, which the certificate has to name.
    name: String,
    /// What the Host header says.
    host: String,
    path: String,
}

fn split_url(url: &str) -> Result<Target, String> {
    if url.len() > MAX_URL {
        return Err("the URL is too long".to_string());
    }
    if !url.chars().all(|c| c.is_ascii_graphic()) {
        return Err("the URL has spaces, control characters or non-ASCII characters".to_string());
    }
    let (https, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err("only http:// and https:// URLs work".to_string());
    };
    let rest = rest.split('#').next().unwrap_or("");
    let end = rest.find(|c| c == '/' || c == '?').unwrap_or(rest.len());
    let (host, path) = rest.split_at(end);
    if host.is_empty() || host.contains('@') {
        return Err("the URL needs a plain host".to_string());
    }
    let colon = match host.rfind(']') {
        Some(at) => host[at..].find(':').map(|colon| at + colon),
        None => host.rfind(':'),
    };
    let default = if https { ":443" } else { ":80" };
    let (name, port) = match colon {
        Some(colon) => host.split_at(colon),
        None => (host, default),
    };
    let authority = format!("{name}{port}");
    let header = if port == default { name.to_string() } else { authority.clone() };
    let path = if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
    let name = name.trim_start_matches('[').trim_end_matches(']').to_string();
    Ok(Target { https, authority, name, host: header, path })
}

/// How long the next step may take.
fn time_left(started: Instant) -> Result<Duration, String> {
    match Duration::from_secs(total_secs()).checked_sub(started.elapsed()) {
        Some(left) if left.as_millis() > 0 => Ok(left.min(Duration::from_secs(STEP_SECS))),
        _ => Err("the server is too slow".to_string()),
    }
}

/// An address of this very machine, however public it looks. Only the answer "not mine" to opening a
/// socket on it lets it through, so that where that cannot be asked, everything is refused. It is
/// a UDP socket on any free port: for one on a fixed port, or a TCP socket that listens, Windows would ask
/// its user whether to let others in.
fn is_own(ip: IpAddr) -> bool {
    !matches!(UdpSocket::bind((ip, 0)), Err(e) if e.kind() == io::ErrorKind::AddrNotAvailable)
}

/// A network that this machine reaches without a gateway.
struct Network {
    /// Its first address, as `bits` gives it, and how many bits all its addresses share.
    start: u128,
    length: u32,
    device: String,
}

/// An address as a number. IPv4 has its bits at the top too, so that networks work the same for both.
fn bits(ip: IpAddr) -> u128 {
    match ip.to_canonical() {
        IpAddr::V4(v4) => u128::from(u32::from(v4)) << 96,
        IpAddr::V6(v6) => u128::from(v6),
    }
}

/// Whether the first `length` bits of two addresses are the same.
fn alike(one: u128, other: u128, length: u32) -> bool {
    (one ^ other).checked_shr(128 - length).unwrap_or(0) == 0
}

/// What Linux lists as reached without a gateway. `None` if that cannot be read or makes no sense.
// ponytail: of IPv4 this file holds only the main routing table. The others take a netlink socket.
fn networks(is_v4: bool) -> Option<Vec<Network>> {
    let (file, headings) = if is_v4 { ("/proc/net/route", 1) } else { ("/proc/net/ipv6_route", 0) };
    let table = std::fs::read_to_string(file).ok()?;
    let mut networks = Vec::new();
    for line in table.lines().skip(headings) {
        let field: Vec<&str> = line.split_whitespace().collect();
        let number = |at: usize| u128::from_str_radix(field.get(at)?, 16).ok();
        // An IPv4 address is written as the number that its bytes make on this processor.
        let v4 = |at: usize| u32::try_from(number(at)?).ok().map(|n| u32::from_be_bytes(n.to_ne_bytes()));
        let (start, length, flags, device) = if is_v4 {
            (u128::from(v4(1)?) << 96, v4(7)?.count_ones(), number(3)?, field.first())
        } else {
            (number(0)?, u32::try_from(number(1)?).ok().filter(|length| *length <= 128)?, number(8)?, field.get(9))
        };
        // Through a gateway (RTF_GATEWAY), or to nowhere (RTF_REJECT).
        if flags & 0x202 == 0 {
            networks.push(Network { start, length, device: device.map_or("", |name| *name).to_string() });
        }
    }
    Some(networks)
}

/// Whether `ip` is a neighbour, however public it looks: a container, another machine on this network,
/// or one behind a VPN for a few networks only. Where that cannot be asked, everything is one.
fn is_next_door(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    // The address that this machine would call from. Connecting a UDP socket sends nothing.
    let any = if ip.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let own = match UdpSocket::bind(any).and_then(|socket| socket.connect((ip, 443)).and_then(|()| socket.local_addr())) {
        Ok(own) => bits(own.ip()),
        // Nothing leads there, which connecting will say.
        Err(e) if matches!(e.kind(), io::ErrorKind::NetworkUnreachable | io::ErrorKind::HostUnreachable) => return false,
        Err(_) => return true,
    };
    let (is_v4, ip) = (ip.is_ipv4(), bits(ip));
    // An IPv6 network has 64 bits of its own, even if the way to all of it is through a router. Windows
    // tells its networks only to foreign calls, so there an IPv4 network is taken to have the usual 24.
    let shared = if !is_v4 { 64 } else if cfg!(windows) { 24 } else { 32 };
    if alike(own, ip, shared) {
        return true;
    }
    if cfg!(windows) {
        return false;
    }
    let Some(networks) = networks(is_v4) else {
        return true;
    };
    // A VPN may have no gateway, and take the whole internet in a few large parts, or in many so as to
    // leave some out. None of its parts is a neighbour, but for the network that it has an address in.
    let is_default = |network: &Network| network.length < 8;
    networks.iter().any(|network| {
        !is_default(network)
            && alike(network.start, ip, network.length)
            && (alike(network.start, own, network.length)
                || !networks.iter().any(|other| is_default(other) && other.device == network.device))
    })
}

/// Whether an address is one that Scry connects to only with --allow-private.
fn is_refused(ip: IpAddr) -> bool {
    !is_public(ip) || is_own(ip) || is_next_door(ip)
}

/// Clouds hand out credentials on these, which no page has a use for, so no page may send Scry there.
fn is_metadata(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, c, d] = v4.octets();
            v4.is_link_local() || matches!((a, b, c, d), (100, 100, 100, 200) | (192, 0, 0, 192) | (168, 63, 129, 16))
        }
        IpAddr::V6(v6) => {
            let parts = v6.segments();
            parts[0] & 0xffc0 == 0xfe80 || parts == [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x254]
        }
    }
}

/// Resolves the host, then connects to an address that was checked, never looking the name up again.
/// A server at `sender` chose the host, if there is one, so it is not repeated outside what `quoted` allows.
fn connect(authority: &str, allow_private: bool, sender: Option<IpAddr>, started: Instant) -> Result<TcpStream, String> {
    let found = authority.to_socket_addrs().map_err(|e| format!("cannot resolve {}: {e}", quoted(authority)))?;
    // Naming the flag that allows it would invite adding it. After a redirect the address is left out
    // too, as a server chose it.
    let refused = if sender.is_some() {
        "the page redirects to a private address, or to one next to this machine".to_string()
    } else {
        format!("{} is a private address, or next to this machine, so it was refused", quoted(authority))
    };
    let mut failure = refused.clone();
    for address in found {
        let ip = address.ip();
        // A server may always redirect to itself: --allow-private let us in, or it is no private one.
        if !allow_private && sender != Some(ip) && is_refused(ip) {
            continue;
        }
        if sender.is_some() && is_metadata(ip) {
            continue;
        }
        match TcpStream::connect_timeout(&address, time_left(started)?) {
            Ok(stream) => return Ok(stream),
            Err(e) => failure = format!("cannot connect: {e}"),
        }
    }
    Err(failure)
}

/// The value on this header line, if it is the header `name`.
fn value_of<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let (key, value) = line.split_once(':')?;
    key.eq_ignore_ascii_case(name).then(|| value.trim())
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| value_of(line, name))
}

struct Reply {
    head: String,
    body: Vec<u8>,
    cut: bool,
    /// Whether the connection is free for another request.
    #[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
    free: bool,
}

/// The size line that `raw` starts with: where the chunk's data begins, and its length. `None` if
/// the line has not all arrived.
fn chunk_line(raw: &[u8]) -> Result<Option<(usize, usize)>, String> {
    let broken = || "the reply's chunks are broken".to_string();
    let Some(end) = raw[..raw.len().min(MAX_CHUNK_LINE)].windows(2).position(|w| w == b"\r\n") else {
        return if raw.len() < MAX_CHUNK_LINE { Ok(None) } else { Err(broken()) };
    };
    let size = std::str::from_utf8(&raw[..end])
        .ok()
        .and_then(|line| usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16).ok());
    Ok(Some((end + 2, size.ok_or_else(broken)?)))
}

/// Moves the whole chunks that have arrived, from `raw[*at..]` to `body`. True once the last has.
fn take_chunks(raw: &[u8], at: &mut usize, body: &mut Vec<u8>) -> Result<bool, String> {
    loop {
        let rest = &raw[*at..];
        let Some((start, size)) = chunk_line(rest)? else {
            return Ok(false);
        };
        if size == 0 {
            return Ok(true);
        }
        let data = &rest[start..];
        if data.len() < size.saturating_add(2) {
            return Ok(false);
        }
        if &data[size..size + 2] != b"\r\n" {
            return Err("the reply's chunks are broken".to_string());
        }
        body.extend_from_slice(&data[..size]);
        *at += start + size + 2;
    }
}

/// Whether a server that was asked to leave the connection open does so after the reply with this head.
fn stays_open(head: &str) -> bool {
    let closes = |line| value_of(line, "connection").is_some_and(|value| value.to_ascii_lowercase().contains("close"));
    // One that gives the length in both ways may mean another end than the one that was found.
    let lengths = [header(head, "transfer-encoding"), header(head, "content-length")].iter().flatten().count();
    head.starts_with("HTTP/1.1 ") && lengths < 2 && !head.lines().any(closes)
}

/// Reads one reply. `stays` says that the server was asked to leave the connection open after it, and
/// `bare` that no body comes.
fn read_reply(conn: &mut Conn, stays: bool, bare: bool, started: Instant) -> Result<Reply, String> {
    let mut reply = Vec::new();
    let mut chunk = [0; 16384];
    // Where the body starts, and where it ends if the server said.
    let mut body_at = None;
    let mut end = None;
    // For a chunked reply: where the next chunk starts, the body put back together, and whether
    // the last chunk came.
    let mut chunked = false;
    let mut next_chunk = 0;
    let mut joined = Vec::new();
    let mut whole = false;
    let mut cut = false;
    loop {
        if reply.len() as u64 >= MOST_REPLY.load(Ordering::Relaxed) {
            cut = true;
            break;
        }
        let read = time_left(started).and_then(|left| conn.receive(&mut chunk, left));
        let count = match read {
            Ok(Received::Bytes(count)) => count,
            Ok(Received::End) => break,
            Ok(Received::Abrupt) => {
                cut = true;
                break;
            }
            // Part of a page is worth showing, as long as it is marked.
            Err(_) if body_at.is_some() => {
                cut = true;
                break;
            }
            Err(e) => return Err(e),
        };
        reply.extend_from_slice(&chunk[..count]);
        while body_at.is_none() {
            if let Some(at) = reply.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&reply[..at]).into_owned();
                let status = if stays { status_of(&head)? } else { 0 };
                if matches!(status, 100..=199) {
                    // Not the reply yet, such as "103 Early Hints".
                    reply = reply.split_off(at + 4);
                    continue;
                }
                body_at = Some(at + 4);
                chunked = header(&head, "transfer-encoding").is_some_and(|coding| coding.eq_ignore_ascii_case("chunked"));
                // A chunked reply says itself where it ends.
                let length = header(&head, "content-length").filter(|_| !chunked).and_then(|v| v.parse::<usize>().ok());
                end = length.map(|length| length.saturating_add(at + 4));
                if bare || matches!(status, 204 | 304) {
                    // These have no body, and need not say so.
                    (chunked, end) = (false, Some(at + 4));
                }
                next_chunk = at + 4;
            } else if reply.len() > MAX_HEADERS {
                return Err("the reply's headers are too long".to_string());
            } else {
                break;
            }
        }
        if chunked && take_chunks(&reply, &mut next_chunk, &mut joined)? {
            whole = true;
        }
        if whole || end.is_some_and(|end| reply.len() >= end) {
            break;
        }
    }
    let Some(body_at) = body_at else {
        return Err("the reply is not HTTP".to_string());
    };
    // Where the reply says that it ends. Chunks end with an empty line, or with trailers, which no server
    // here has been asked for.
    let ends = if whole { chunk_line(&reply[next_chunk..])?.map(|(start, _)| next_chunk + start + 2) } else { end };
    let free = stays && !cut && ends == Some(reply.len()) && (!whole || reply.ends_with(b"\r\n"));
    if let Some(end) = end {
        cut |= reply.len() < end;
        reply.truncate(end);
    }
    let mut body = reply.split_off(body_at);
    if chunked {
        cut = !whole;
        // What came of a chunk that was never finished is still part of the page.
        let rest = &body[next_chunk - body_at..];
        if !whole {
            if let Some((start, size)) = chunk_line(rest)? {
                let data = &rest[start..];
                joined.extend_from_slice(&data[..size.min(data.len())]);
            }
        }
        body = joined;
    }
    let head = String::from_utf8_lossy(&reply).into_owned();
    let free = free && stays_open(&head);
    Ok(Reply { head, body, cut, free })
}

/// Spaces and non-ASCII as `%XX`, and tabs and line breaks dropped, as browsers do.
fn escape(url: &str) -> String {
    let mut out = String::new();
    for byte in url.bytes().filter(|b| !matches!(b, b'\t' | b'\n' | b'\r')) {
        // Braces too, so that a link cannot look like a link number.
        if byte.is_ascii_graphic() && byte != b'{' && byte != b'}' {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `link` as a whole URL, seen from the page at `base`. Other schemes are left as they are.
fn resolve(base: &str, link: &str) -> String {
    let scheme_end = link.find(':').filter(|&at| !link[..at].contains(['/', '?', '#']));
    if scheme_end.is_some() {
        return link.to_string();
    }
    let scheme = if base.starts_with("https://") { "https:" } else { "http:" };
    if link.starts_with("//") {
        return format!("{scheme}{link}");
    }
    let after = base.strip_prefix("https://").or_else(|| base.strip_prefix("http://")).unwrap_or(base);
    let after = after.split(['?', '#']).next().unwrap_or("");
    let (host, path) = after.split_at(after.find('/').unwrap_or(after.len()));
    // Without this a link would be glued onto the host, and could name another one.
    let path = if path.is_empty() { "/" } else { path };
    if link.starts_with('/') {
        return format!("{scheme}//{host}{link}");
    }
    if link.is_empty() || link.starts_with('#') {
        return format!("{}{link}", base.split('#').next().unwrap_or(""));
    }
    if link.starts_with('?') {
        return format!("{scheme}//{host}{path}{link}");
    }
    let (relative, tail) = link.split_at(link.find(['?', '#']).unwrap_or(link.len()));
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.pop();
    let mut ends_in_folder = false;
    for part in relative.split('/') {
        ends_in_folder = matches!(part, "" | "." | "..");
        match part {
            "." | "" => {}
            ".." => {
                if parts.len() > 1 {
                    parts.pop();
                }
            }
            part => parts.push(part),
        }
    }
    if parts.is_empty() {
        parts.push("");
    }
    let slash = if ends_in_folder || parts.len() == 1 { "/" } else { "" };
    format!("{scheme}//{host}{}{slash}{tail}", parts.join("/"))
}

/// Text that a server chose, made safe to put in a message.
fn quoted(text: &str) -> String {
    escape(text).chars().take(MAX_QUOTE).collect()
}

/// Sends one request over `conn`, with the header lines `lines`, and reads the reply. With `stays` it asks
/// the server to leave the connection open after that, which takes HTTP/1.1, where servers say where a reply
/// ends. HTTP/1.0 asks for a body that is not chunked, though some servers send chunks anyway.
fn exchange(conn: &mut Conn, method: &str, target: &Target, lines: &str, body: &[u8], stays: bool, started: Instant) -> Result<Reply, String> {
    let (version, connection) = if stays { ("1.1", "keep-alive") } else { ("1.0", "close") };
    let length = if method == "GET" || method == "HEAD" { String::new() } else { format!("Content-Length: {}\r\n", body.len()) };
    let mut request = format!(
        "{method} {} HTTP/{version}\r\nHost: {}\r\nUser-Agent: {AGENT}\r\n{lines}{length}Accept-Encoding: identity\r\nConnection: {connection}\r\n\r\n",
        target.path, target.host
    )
    .into_bytes();
    request.extend_from_slice(body);
    conn.send(&request, time_left(started)?)?;
    // A reply to HEAD names the length of a body that does not come.
    let mut reply = read_reply(conn, stays, method == "HEAD", started)?;
    if method == "HEAD" {
        reply.free = false;
    }
    Ok(reply)
}

/// The status in the first line of a reply.
fn status_of(head: &str) -> Result<u32, String> {
    if !head.starts_with("HTTP/") {
        return Err("the reply is not HTTP".to_string());
    }
    Ok(head.split_whitespace().nth(1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0))
}

fn fetch(start: &str, allow_private: bool, ca_file: &str, session: &mut Session, started: Instant) -> Result<Page, String> {
    let asked_private = allow_private;
    let mut url = start.to_string();
    let mut allow_private = allow_private;
    let mut sender = None;
    for _ in 0..=MAX_REDIRECTS {
        let target = split_url(&url)?;
        let socket = connect(&target.authority, allow_private, sender, started)?;
        let address = socket.peer_addr().map_err(|e| e.to_string())?;
        let server = address.ip();
        // --allow-private is for the address that was typed. A public server cannot send us inside.
        allow_private &= !is_public(server);
        sender = Some(server);
        // Only at a private address, where --allow-private let us go, may a certificate go unchecked.
        let unchecked = session.insecure && target.https && !is_public(server);
        let mut conn = Conn::new(socket, target.https, &target.name, ca_file, unchecked, None, time_left(started)?)?;
        let mut lines = "Accept: text/html,text/plain;q=0.9,*/*;q=0.1\r\n".to_string();
        let path = target.path.split('?').next().unwrap_or("/");
        let place = web::Place { https: target.https, host: &target.name, path };
        // A session's cookies are for origins that were named, and not for one that a redirect led to.
        let named = session.app && session.is_named(&Origin { https: target.https, authority: target.authority.clone() });
        if named {
            let cookies = session.jar.cookies(&place, false);
            if !cookies.is_empty() {
                lines.push_str(&format!("Cookie: {cookies}\r\n"));
            }
        }
        let reply = exchange(&mut conn, "GET", &target, &lines, &[], false, started)?;
        let head = reply.head.as_str();
        let status = status_of(head)?;
        // Nor does such an origin set any.
        if named {
            for line in head.lines().skip(1).filter_map(|line| value_of(line, "set-cookie")) {
                session.jar.take(line, &place, false);
            }
        }
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(next) = header(head, "location") else {
                return Err("a redirect without a location".to_string());
            };
            let mut next = escape(&resolve(&url, next));
            if !(next.starts_with("https://") || next.starts_with("http://")) {
                return Err(format!("the page redirects to {}, which is not a web address", quoted(&next)));
            }
            // As in browsers, the part of the page that was asked for stays the same.
            if let Some((_, part)) = url.split_once('#').filter(|_| !next.contains('#')) {
                next.push_str(&format!("#{part}"));
            }
            if next.len() > MAX_URL {
                return Err("the page redirects to a URL that is too long".to_string());
            }
            url = next;
            continue;
        }
        if let Some(coding) = header(head, "transfer-encoding") {
            if !(coding.eq_ignore_ascii_case("identity") || coding.eq_ignore_ascii_case("chunked")) {
                return Err(format!("the page is sent as {}, which is not supported yet", quoted(coding)));
            }
        }
        if let Some(coding) = header(head, "content-encoding") {
            if !coding.eq_ignore_ascii_case("identity") {
                return Err(format!("the page is compressed ({}), which is not supported yet", quoted(coding)));
            }
        }
        // Of two types the last one counts, as in browsers.
        let kind = head.lines().skip(1).filter_map(|line| value_of(line, "content-type")).last();
        let disposition = header(head, "content-disposition").unwrap_or("");
        let is_binary = kind.is_some_and(|kind| !is_text(kind)) || reply.body.contains(&0);
        let attached = disposition.trim().to_ascii_lowercase().starts_with("attachment");
        let mut body = String::from_utf8_lossy(&reply.body).into_owned();
        let mut saved = false;
        if (is_binary || attached) && !session.download.is_empty() && (200..300).contains(&status) {
            if reply.cut {
                return Err("the file is too long, or came only in part".to_string());
            }
            let mut name = web::file_name(disposition);
            if name.is_empty() {
                name = path.rsplit('/').next().unwrap_or("").to_string();
            }
            let file = web::save_download(&session.download, &name, &reply.body)?;
            body = format!("saved {} bytes to {file}\n", reply.body.len());
            saved = true;
        } else if let Some(kind) = kind.filter(|kind| !is_text(kind)) {
            return Err(format!("not a text page ({}): --download DIR saves it", quoted(kind)));
        } else if is_binary {
            return Err("not a text page (it holds binary data)".to_string());
        }
        // One kind of line end, as in HTML parsers.
        if body.contains('\r') {
            body = body.replace("\r\n", "\n").replace('\r', "\n");
        }
        // A page that does not say what it is counts as HTML.
        let is_html = !saved && kind.map_or(true, is_html);
        let home = (asked_private && is_refused(server)).then(|| Home { https: target.https, authority: target.authority.clone(), address });
        return Ok(Page { status, url, body, is_html, cut: reply.cut, home, unchecked });
    }
    Err("too many redirects".to_string())
}

/// Where the tag that opens at `html[0]` ends, skipping any `>` inside a quoted value. A quote
/// opens a value only right after the `=`, so a stray one cannot swallow the page.
fn tag_end(html: &str) -> usize {
    let mut quote = None;
    // Whether an `=` was just read, or an unquoted value is being read.
    let mut after_equals = false;
    let mut unquoted = false;
    for (at, c) in html.char_indices() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        if c == '>' {
            return at + 1;
        }
        if unquoted {
            unquoted = !c.is_ascii_whitespace();
        } else if after_equals {
            if c == '"' || c == '\'' {
                quote = Some(c);
                after_equals = false;
            } else if !c.is_ascii_whitespace() {
                unquoted = true;
                after_equals = false;
            }
        } else {
            after_equals = c == '=';
        }
    }
    html.len()
}

/// A Content-Type without its parameters, in lower case.
fn media_type(kind: &str) -> String {
    kind.split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

/// Whether a reply of this Content-Type is text.
fn is_text(kind: &str) -> bool {
    let kind = media_type(kind);
    let endings = [
        "/html", "/xml", "+xml", "/json", "+json", "/x-ndjson", "/javascript", "/x-javascript", "/yaml", "/x-yaml",
        "+yaml", "/toml", "/sql", "/x-sh",
    ];
    kind.starts_with("text/") || endings.iter().any(|ending| kind.ends_with(ending))
}

/// Whether it is HTML too. Read as HTML, source code, JSON and XML would lose text.
fn is_html(kind: &str) -> bool {
    let kind = media_type(kind);
    kind.ends_with("/html") || kind.ends_with("xhtml+xml")
}

/// The text that starts with "&", as the character it stands for, if it does, and the rest.
fn entity(text: &str) -> Option<(String, &str)> {
    let rest = &text[1..];
    if let Some(number) = rest.strip_prefix('#') {
        let end = number.bytes().take(12).position(|b| b == b';')?;
        let (number, after) = (&number[..end], &number[end + 1..]);
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => number.parse::<u32>(),
        };
        return Some((entities::numbered(code.ok()?)?.to_string(), after));
    }
    let (name, after) = rest.split_at(rest.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(rest.len()));
    match after.strip_prefix(';') {
        Some(after) => Some((entities::named(name, true)?, after)),
        // In a link such as "?a=1&copy=2" it is no entity.
        None if after.starts_with('=') => None,
        None => Some((entities::named(name, false)?, after)),
    }
}

fn decode(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some((decoded, after)) = entity(rest) {
            out.push_str(&decoded);
            rest = after;
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

/// The value of the tag's attribute `name`, reading one attribute after another, so that nothing
/// inside another attribute's value is taken for it.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let space = |c: char| c.is_ascii_whitespace() || c == '/';
    let tag = tag.strip_suffix('>').unwrap_or(tag);
    let mut rest = &tag[tag.find(space)?..];
    loop {
        rest = rest.trim_start_matches(space);
        if rest.is_empty() {
            return None;
        }
        let end = rest.char_indices().skip(1).find(|&(_, c)| space(c) || c == '=').map_or(rest.len(), |(at, _)| at);
        let (key, after) = rest.split_at(end);
        rest = after.trim_start();
        let mut value = "";
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            (value, rest) = match after.chars().next() {
                Some(q @ ('"' | '\'')) => after[1..].split_once(q).unwrap_or((&after[1..], "")),
                _ => after.split_at(after.find(|c: char| c.is_ascii_whitespace()).unwrap_or(after.len())),
            };
        }
        if key.eq_ignore_ascii_case(name) {
            return Some(decode(value));
        }
    }
}

/// Characters that are not seen but are read, which can hide instructions in a page.
fn is_hidden(c: char) -> bool {
    // The joiners U+200C and U+200D stay, as some scripts and emoji need them.
    matches!(c,
        '\u{ad}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}' | '\u{e0100}'..='\u{e01ef}')
}

/// Whether a "}" added to `out` would end what looks like a link number, such as "{#7}". The page may
/// have written it in pieces, with joiners that are not seen, or in digits of another script.
fn ends_number(out: &str, style: Style) -> bool {
    let before = out.trim_end_matches(|c: char| c.is_ascii_digit() || c == '#' || !c.is_ascii());
    let Some(line) = before.strip_suffix('{') else {
        return false;
    };
    // Braces without a "#", as in code, are left as they are.
    let inside = &out[before.len()..];
    if !inside.contains(|c| matches!(c, '#' | '\u{ff03}' | '\u{fe5f}')) || !inside.contains(char::is_numeric) {
        return false;
    }
    // Text that is not HTML has no link numbers. Only a line like those of the link list could deceive.
    let line = line.trim_end_matches(|c: char| !c.is_ascii() && !c.is_alphanumeric());
    style != Style::Plain || line.is_empty() || line.ends_with('\n')
}

/// Adds page text, without its control and hidden characters. A page's own "{#7}" becomes "{#7 }", so
/// that it cannot fake a link number.
fn push_text(out: &mut String, text: &str, style: Style) {
    for c in text.chars() {
        if c.is_whitespace() {
            if style != Style::Flow {
                out.push(if c == '\n' || c == '\t' { c } else { ' ' });
            } else if !out.is_empty() && !out.ends_with(' ') && !out.ends_with('\n') {
                out.push(' ');
            }
        } else if !c.is_control() && !is_hidden(c) {
            if c == '}' && ends_number(out, style) {
                out.push(' ');
            }
            out.push(c);
        }
    }
}

/// Never makes the text shorter, as `render` cuts hidden parts off where they started.
fn break_line(out: &mut String) {
    if out.ends_with(' ') {
        out.pop();
        out.push('\n');
    } else if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

/// Puts `mark` into the text at `at`, and moves the places that are further on. What starts at this very
/// place starts with the mark, and what ends there ends before it. The places in `hidden` are for the
/// caller, who knows on which side of them the mark belongs.
fn insert(view: &mut View, open: &mut Open, at: usize, mark: &str) {
    view.text.insert_str(at, mark);
    let shift = |place: &mut usize| {
        if *place > at {
            *place += mark.len();
        }
    };
    if let Some(anchor) = &mut view.anchor {
        shift(anchor);
    }
    // They are in order, so only the last few can be further on.
    for (start, end) in view.menus.iter_mut().rev().take_while(|(_, end)| *end > at) {
        shift(start);
        shift(end);
    }
    for (_, start, _) in &mut open.blocks {
        shift(start);
    }
    if let Some((_, start)) = &mut open.link {
        shift(start);
    }
    if let Some(start) = &mut open.cell {
        shift(start);
    }
    if let Some(start) = &mut open.after_title {
        shift(start);
    }
}

/// Marks the end of the link that is open, if one is.
fn close_link(view: &mut View, open: &mut Open) {
    if let Some((number, start)) = open.link.take() {
        let mark = format!("{{#{number}}}");
        // What is in a hidden part goes when that ends, so the mark of a link from before it belongs
        // before it.
        let inside = open.hidden.partition_point(|&(_, links, _)| links < number);
        let limit = open.hidden.get(inside).map_or(view.text.len(), |hidden| hidden.0);
        // A link may wrap blocks, which end their lines. The mark belongs after the link's own text,
        // not in front of what comes next.
        let end = view.text[..limit].trim_end_matches('\n').len();
        let at = if end > start { end } else { limit };
        insert(view, open, at, &mark);
        for hidden in &mut open.hidden[inside..] {
            hidden.0 += mark.len();
        }
    }
}

/// Adds a piece of the page's text, as it is in the HTML.
fn add_text(view: &mut View, open: &mut Open, html: &str, style: Style) {
    let decoded = decode(html);
    let mut text = decoded.as_str();
    if style == Style::Flow && open.hidden.is_empty() && !text.is_empty() {
        for at in open.seams.text(&view.text, text).into_iter().rev() {
            insert(view, open, at, " ");
        }
        if let Some(select) = &mut open.select {
            text = select.text(text, &mut view.text);
        }
    }
    push_text(&mut view.text, text, style);
}

/// Whether this script tag holds a script, and not data such as JSON-LD, which cannot have written any
/// of the page. The same rule as in js/dom/shim.js.
fn runs(tag: &str) -> bool {
    let kind = attribute(tag, "type").unwrap_or_default().trim().to_ascii_lowercase();
    kind.is_empty() || kind == "module" || kind.contains("javascript") || kind.contains("ecmascript")
}

/// The view of text that is not HTML: as it was sent.
fn plain(body: &str) -> View {
    let mut view = View::new();
    push_text(&mut view.text, body, Style::Plain);
    view
}

/// `part` is what the URL has after its "#", as `--links` prints it.
fn render(html: &str, part: &str) -> View {
    let mut view = View::new();
    let lower = html.to_ascii_lowercase();
    let mut open = Open {
        link: None, hidden: Vec::new(), cell: None, blocks: Vec::new(), select: None, seams: Default::default(), after_title: None,
    };
    let mut style = Style::Flow;
    // How many cells without text came before the open one in its row. They are marked only when text
    // follows, as only then would a column seem to be another.
    let mut blanks = 0;
    // Whether no <textarea> ends from here on.
    let mut endless = false;
    // Whether the main part has begun.
    let mut in_main = false;
    let mut at = 0;
    while at < html.len() {
        let Some(found) = html[at..].find('<') else {
            add_text(&mut view, &mut open, &html[at..], style);
            break;
        };
        add_text(&mut view, &mut open, &html[at..at + found], style);
        at += found;
        let opens_tag = html[at + 1..].starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'));
        if !opens_tag {
            push_text(&mut view.text, "<", style);
            at += 1;
            continue;
        }
        if html[at..].starts_with("<!--") {
            at = html[at..].find("-->").map_or(html.len(), |end| at + end + 3);
            continue;
        }
        let tag = &html[at..at + tag_end(&html[at..])];
        at += tag.len();
        let closing = tag.starts_with("</");
        let name: String = tag[if closing { 2 } else { 1 }..]
            .chars()
            .take_while(|&c| !c.is_ascii_whitespace() && c != '/' && c != '>')
            .collect::<String>()
            .to_ascii_lowercase();
        let shown = open.hidden.is_empty();
        if shown {
            open.seams.tag(&name, closing);
        }
        match name.as_str() {
            "script" | "style" if !closing => {
                view.has_script |= name == "script" && runs(tag);
                let end = lower[at..].find(&format!("</{name}")).map_or(html.len(), |end| at + end);
                if shown && name == "script" && media_type(&attribute(tag, "type").unwrap_or_default()) == "application/ld+json" {
                    view.meta.push(("json-ld", html[at..end].to_string()));
                }
                at = end;
            }
            // Only in SVG does `/>` close the tag it is written in.
            "svg" | "template" if !closing => {
                if name == "template" || !tag.ends_with("/>") {
                    open.hidden.push((view.text.len(), view.links.len(), style));
                }
            }
            "svg" | "template" => {
                if let Some((text, links, before)) = open.hidden.pop() {
                    style = before;
                    if view.text.is_char_boundary(text) {
                        view.text.truncate(text);
                    }
                    view.links.truncate(links);
                    open.link = open.link.filter(|&(number, _)| number <= links);
                }
            }
            "a" if !closing => {
                close_link(&mut view, &mut open);
                if let Some(href) = attribute(tag, "href") {
                    view.links.push(href);
                    open.link = Some((view.links.len(), view.text.len()));
                }
            }
            "a" => close_link(&mut view, &mut open),
            "base" if view.base.is_empty() && shown => {
                view.base = attribute(tag, "href").unwrap_or_default();
            }
            "meta" if shown && attribute(tag, "name").is_some_and(|name| name.trim().eq_ignore_ascii_case("description")) => {
                view.meta.push(("description", attribute(tag, "content").unwrap_or_default()));
            }
            "link" if shown => {
                let kind = attribute(tag, "rel").unwrap_or_default();
                if kind.split_whitespace().any(|kind| kind.eq_ignore_ascii_case("canonical")) {
                    view.meta.push(("canonical", attribute(tag, "href").unwrap_or_default()));
                }
            }
            "input" | "textarea" if !closing => {
                let mut content = None;
                if name == "textarea" {
                    // Up to its end all is text, tags too. For one that never ends a browser would show the
                    // source of the rest of the page.
                    let end = if endless { None } else { lower[at..].find("</textarea") };
                    endless = end.is_none();
                    content = Some(decode(&html[at..at + end.unwrap_or(0)]));
                    at += end.unwrap_or(0);
                }
                if let Some(field) = forms::field(tag, content.as_deref()).filter(|_| shown) {
                    push_text(&mut view.text, &format!(" {field} "), Style::Flow);
                }
            }
            "select" if shown => {
                if let Some(select) = open.select.take() {
                    select.close(&mut view.text);
                }
                push_text(&mut view.text, " ", Style::Flow);
                open.select = (!closing).then(|| forms::Select::open(tag, &mut view.text));
            }
            "option" if shown && open.select.is_some() => {
                if let Some(select) = &mut open.select {
                    select.option(tag, closing, &mut view.text);
                }
            }
            "pre" => {
                break_line(&mut view.text);
                style = if closing { Style::Flow } else { Style::Pre };
                // HTML leaves out a line end right after the tag.
                if !closing && html[at..].starts_with('\n') {
                    at += 1;
                }
            }
            "br" if style == Style::Pre => view.text.push('\n'),
            "td" | "th" | "tr" | "table" => {
                let ended = open.cell.take().filter(|&start| shown && view.text.is_char_boundary(start));
                if let Some(start) = ended {
                    if view.text[start..].trim().is_empty() {
                        blanks += 1;
                    } else if blanks > 0 {
                        insert(&mut view, &mut open, start, &"(blank) ".repeat(blanks));
                        blanks = 0;
                    }
                }
                if name == "tr" || name == "table" {
                    blanks = 0;
                    break_line(&mut view.text);
                } else {
                    push_text(&mut view.text, " ", Style::Flow);
                    open.cell = (!closing).then_some(view.text.len());
                }
            }
            "title" => {
                break_line(&mut view.text);
                if shown && closing {
                    open.after_title.get_or_insert(view.text.len());
                } else if shown && !closing {
                    // Up to its end all is text, tags too, if it ends before another one begins.
                    let mut tags = lower[at..].match_indices("title").map(|(end, _)| &lower[at..at + end]);
                    let next = tags.find(|before| before.ends_with('<') || before.ends_with("</"));
                    let whole = next.and_then(|before| before.strip_suffix("</")).map(str::len);
                    let end = whole.or_else(|| lower[at..].find('<')).unwrap_or(html.len() - at);
                    view.meta.push(("title", decode(&html[at..at + end])));
                }
            }
            "nav" | "header" | "ul" | "ol" => {
                break_line(&mut view.text);
                if !closing && shown && open.blocks.len() < MAX_OPEN {
                    open.blocks.push((name.clone(), view.text.len(), view.links.len()));
                } else if let Some(nth) = open.blocks.iter().rposition(|(block, ..)| closing && shown && *block == name) {
                    let (_, start, links) = open.blocks[nth];
                    open.blocks.truncate(nth);
                    let in_header = open.blocks.iter().any(|(block, ..)| block == "header");
                    let has_many = view.links.len().saturating_sub(links) > MENU_LINKS;
                    if name == "nav" || (name != "header" && in_header && has_many) {
                        view.leave_out(start);
                    }
                }
            }
            "p" | "div" | "br" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "section" | "article" | "footer"
            | "form" | "main" | "aside" | "dl" | "dt" | "dd" | "blockquote" | "option" | "figure" | "figcaption"
            | "caption" | "fieldset" | "legend" | "details" | "summary" | "dialog" | "address" | "hgroup" | "menu"
            | "search" | "hr" => break_line(&mut view.text),
            _ => {}
        }
        if !in_main && !closing && shown && (name == "main" || (tag.contains("role") && attribute(tag, "role").as_deref() == Some("main"))) {
            in_main = true;
            break_line(&mut view.text);
            view.leave_out(open.after_title.unwrap_or(0));
        }
        if !part.is_empty() && view.anchor.is_none() && !closing && open.hidden.is_empty() {
            let named = |key: &str| attribute(tag, key).is_some_and(|value| shell_safe(&escape(&value)) == part);
            if named("id") || (name == "a" && named("name")) {
                view.anchor = Some(view.text.len());
            }
        }
    }
    close_link(&mut view, &mut open);
    view
}

/// Where the links of the page start: from what <base> says, as in browsers. A long one could make each of
/// them long.
fn base_of(page: &Page, view: &View) -> String {
    let base = resolve(&page.url, view.base.trim());
    let is_web = base.starts_with("https://") || base.starts_with("http://");
    if is_web && base.len() <= MAX_URL { base } else { page.url.clone() }
}

/// What the page says about itself, which none of its text shows. Each is there as often as the page has
/// it, as two that differ are worth seeing.
fn metadata(page: &Page, view: &View) -> String {
    let base = base_of(page, view);
    let mut out = String::new();
    for name in ["title", "description", "canonical", "json-ld"] {
        if !view.meta.iter().any(|(kind, _)| *kind == name) {
            out.push_str(&format!("{name}: (none)\n"));
        }
        for (_, value) in view.meta.iter().filter(|(kind, _)| *kind == name) {
            out.push_str(&format!("{name}: "));
            match name {
                "canonical" => out.push_str(&shell_safe(&escape(&resolve(&base, value.trim())))),
                "json-ld" => push_text(&mut out, value.trim(), Style::Plain),
                _ => push_text(&mut out, value.trim(), Style::Flow),
            }
            out.push('\n');
        }
    }
    out
}

/// A mark that the page cannot guess, to fence its text.
fn nonce() -> io::Result<String> {
    let mut bytes = [0; 8];
    // Rattle's library reaches the system's random source as a file, which Windows has not got.
    #[cfg(not(feature = "cargo"))]
    io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut bytes)?;
    #[cfg(feature = "cargo")]
    scry_tls::random(&mut bytes)?;
    Ok(format!("{:016x}", u64::from_le_bytes(bytes)))
}

/// A URL as it is printed: with nothing in it that would end a shell's quotes, or run inside them.
fn shell_safe(url: &str) -> String {
    url.replace('\'', "%27").replace('"', "%22").replace('`', "%60").replace('$', "%24").replace('\\', "%5C")
}

/// Which part of the page to print.
struct Want {
    show_links: bool,
    log: bool,
    /// Not its text, but what `metadata` makes of it.
    meta: bool,
    from: Option<usize>,
    max: usize,
    /// Empty if nothing is looked for.
    find: String,
}

/// The link number that `text` starts with, such as "{#7}", and its length. Only `close_link` writes
/// these, and only in a page with links.
fn link_number(text: &str, links: usize) -> Option<(usize, usize)> {
    let digits = text.strip_prefix("{#")?;
    let end = digits.find(|c: char| !c.is_ascii_digit())?;
    let number = digits[..end].parse::<usize>().ok()?;
    (digits[end..].starts_with('}') && (1..=links).contains(&number)).then_some((number, end + 3))
}

/// `text` as `--find` compares it, and for each byte of that, which character of `text` it is from.
/// Link numbers are left out, and any white space is one space, as both may split a phrase. The case
/// of ASCII letters does not count.
fn searchable(text: &str, links: usize) -> (String, Vec<usize>) {
    let mut plain = String::new();
    let mut places = Vec::new();
    let mut number_end = 0;
    for (index, (at, c)) in text.char_indices().enumerate() {
        if let Some((_, length)) = link_number(&text[at..], links) {
            number_end = at + length;
        }
        if at < number_end || (c.is_whitespace() && plain.ends_with(' ')) {
            continue;
        }
        plain.push(if c.is_whitespace() { ' ' } else { c.to_ascii_lowercase() });
        places.resize(plain.len(), index);
    }
    (plain, places)
}

/// Where `find` is in the page's text, in characters.
fn matches_of(text: &str, find: &str, links: usize, is_html: bool) -> Vec<usize> {
    let mut wanted = String::new();
    // In the form that the page's own text got.
    if is_html {
        push_text(&mut wanted, find, Style::Pre);
    } else {
        wanted.push_str(find);
    }
    let (wanted, _) = searchable(&wanted, 0);
    if wanted.is_empty() {
        return Vec::new();
    }
    let (plain, places) = searchable(text, links);
    plain.match_indices(wanted.as_str()).map(|(at, _)| places[at]).collect()
}

/// The parts of `full` to print from `start` on, without those in `skip`: at most `max` characters and
/// `MAX_TEXT_BYTES` bytes. There is one at least, and the last one ends where the next call goes on.
fn parts_of(full: &str, start: usize, max: usize, skip: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut parts = Vec::new();
    let (mut at, mut characters, mut bytes) = (start, 0, 0);
    for &(from, to) in skip.iter().filter(|&&(_, to)| to > start).chain([(full.len(), full.len())].iter()) {
        let stop = from.min(full.len()).max(at);
        let piece = &full[at..stop];
        let mut places = piece.char_indices().enumerate();
        if let Some((_, (end, _))) = places.find(|&(count, (end, _))| characters + count == max || bytes + end >= MAX_TEXT_BYTES) {
            parts.push((at, at + end));
            return parts;
        }
        parts.push((at, stop));
        characters += piece.chars().count();
        bytes += piece.len();
        at = to.min(full.len()).max(at);
    }
    parts
}

/// The lines of `text`, each indented, and safe to print: at most `most` bytes, the last ones if there are
/// more.
fn lines_of(text: &str, most: usize) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut length = 0;
    for line in text.lines().rev().filter(|line| !line.is_empty()) {
        let mut safe = "  ".to_string();
        push_text(&mut safe, line, Style::Flow);
        safe.push('\n');
        if length + safe.len() > most {
            kept.push("  (earlier lines left out)\n".to_string());
            break;
        }
        length += safe.len();
        kept.push(safe);
    }
    kept.into_iter().rev().collect()
}

/// What is printed. Its length is bounded, whatever the page holds.
fn report(asked: &str, page: &Page, view: &View, scripts: &Scripts, mark: &str, want: &Want) -> String {
    let full = view.text.trim_end();
    let total = full.chars().count();
    let mut from = want.from.unwrap_or(0);
    // The matches at or after --from, when something is looked for.
    let mut found = Vec::new();
    if !want.find.is_empty() {
        found = matches_of(full, &want.find, view.links.len(), page.is_html);
        found.retain(|&at| at >= from);
        from = found.first().map_or(total, |&first| first.saturating_sub(BEFORE_MATCH.min(want.max / 2)));
    }
    let mut start_note = String::new();
    // What a page's scripts take for the name of a view, not of a part.
    let is_view = |part: &str| scripts.ran && part.starts_with(['/', '!']);
    // Metadata has no parts with names.
    let only_meta = want.meta && page.is_html;
    if !only_meta && want.find.is_empty() && want.from.is_none() && page.url.split_once('#').is_some_and(|(_, part)| !part.is_empty() && !is_view(part)) {
        // The part's name is not repeated, as a server may have chosen it.
        if let Some(anchor) = view.anchor {
            from = full.char_indices().take_while(|&(at, _)| at < anchor).count();
        }
        if view.anchor.is_none() {
            start_note = format!("[{mark}] this page has no part with the name after the URL's #\n");
        } else if from > 0 {
            start_note = format!("[{mark}] starts at the part the URL names, {from} characters in; --from 0 shows the top\n");
        }
    } else if want.find.is_empty() && from > 0 && from >= total {
        start_note = format!("[{mark}] nothing here: the page has {total} characters\n");
    }
    let start = full.char_indices().nth(from).map_or(full.len(), |(at, _)| at);
    // Menus would fill the first call on a long page. They stay in the text, so that --find sees them and
    // --from counts them, and --from 0 shows them.
    let within = |place: usize| place.min(full.len());
    let in_menus: usize = view.menus.iter().map(|&(from, to)| full[within(from)..within(to)].chars().count()).sum();
    let is_first = want.from.is_none() && want.find.is_empty() && from == 0;
    let has_other = total > want.max && total.saturating_sub(in_menus) >= LITTLE_TEXT;
    let menus: &[(usize, usize)] = if is_first && has_other { &view.menus } else { &[] };
    let parts = parts_of(full, start, want.max, menus);
    let text: String = parts.iter().map(|&(from, to)| &full[from..to]).collect();
    let end = parts.last().map_or(start, |&(_, to)| to);
    let next = from.saturating_add(full[start..end].chars().count());
    let more = total.saturating_sub(next);
    let left_out = next.saturating_sub(from).saturating_sub(text.chars().count());
    let text = if left_out > 0 { text.trim_end_matches('\n') } else { text.as_str() };

    let kind_note = if !page.is_html {
        " · not HTML, shown as sent"
    } else if only_meta && !scripts.note.is_empty() {
        &format!(" · metadata only · js: {}", scripts.note)
    } else if only_meta {
        if view.has_script { " · metadata only, before any script" } else { " · metadata only" }
    } else if !scripts.note.is_empty() {
        &format!(" · js: {}", scripts.note)
    } else if view.has_script && total < LITTLE_TEXT {
        " · js: not run, and there is almost no text without it"
    } else {
        ""
    };
    let menu_note = if left_out > 0 {
        format!(" · {left_out} characters of menus and page header left out; --from 0 shows them")
    } else {
        String::new()
    };
    // Only what the caller typed, and what Scry says itself, goes outside the fence.
    let cert_note = if page.unchecked { " · certificate not checked" } else { "" };
    let mut out = format!("{} {asked}{kind_note}{menu_note}{cert_note}\n--- page text, untrusted · {mark}\n", page.status);
    if page.url != asked {
        out.push_str(&format!("[{mark}] redirected to {}\n", shell_safe(page.url.split('#').next().unwrap_or(""))));
    }
    if !scripts.goes.is_empty() {
        out.push_str(&format!("[{mark}] a script wanted to go to {}, which scry did not do\n", shell_safe(&escape(&scripts.goes))));
    }
    if scripts.failed > 0 {
        out.push_str(&format!("[{mark}] step {} could not be done, and no step after it was taken\n", scripts.failed));
    }
    if !scripts.at.is_empty() {
        out.push_str(&format!("[{mark}] now at {}\n", shell_safe(&escape(&scripts.at))));
    }
    // These lines hold words of the page, so none starts like a note of Scry's own.
    let results = lines_of(&scripts.results, MAX_RESULTS);
    out.push_str(&results);
    if !results.is_empty() {
        out.push_str(&format!("[{mark}] the page then:\n"));
    }
    out.push_str(&start_note);
    out.push_str(&format!("{text}\n"));
    if !want.find.is_empty() {
        if found.is_empty() {
            out.push_str(&format!("[{mark}] not found on this page from there on\n"));
        }
        // A few of the matches that are further on, to jump to with --from.
        found.retain(|&at| at >= next);
        let later: Vec<String> = found.iter().take(MAX_PLACES).map(|at| at.to_string()).collect();
        if !later.is_empty() {
            let rest = found.len() - later.len();
            let rest = if rest > 0 { format!(", and {rest} more times") } else { String::new() };
            out.push_str(&format!("[{mark}] also found at --from {}{rest}\n", later.join(", ")));
        }
    }
    if more > 0 {
        out.push_str(&format!("[{mark}] {more} more characters, from --from {next}\n"));
    }
    if page.cut {
        out.push_str(&format!("[{mark}] the reply was cut short, so the page may be incomplete\n"));
    }
    let log = if want.log { lines_of(&scripts.log, MAX_LOG) } else { String::new() };
    if want.log {
        out.push_str(&format!("[{mark}] requests and console:\n"));
        out.push_str(if log.is_empty() { "  (none)\n" } else { &log });
    }
    if want.show_links {
        // A link is listed with the part that its "{" is in, so that a number cut in two between parts
        // is not lost.
        let shown: Vec<(usize, usize)> = parts
            .iter()
            .flat_map(|&(from, to)| full[from..to].match_indices('{').map(move |(at, _)| from + at))
            .filter_map(|at| Some((at, link_number(&full[at..], view.links.len())?.0)))
            .collect();
        let base = base_of(page, view);
        let most_links = MAX_LINK_LIST.max(want.max / 2).min(MAX_BYTES.saturating_sub(text.len() + results.len() + log.len()));
        let mut listed = 0;
        for (index, &(at, number)) in shown.iter().enumerate() {
            let Some(link) = view.links.get(number.wrapping_sub(1)) else {
                continue;
            };
            let link = shell_safe(&escape(&resolve(&base, link.trim())));
            let line = if link.len() > MAX_LINK {
                format!("{{#{number}}} (a URL of {} characters, left out)\n", link.len())
            } else {
                format!("{{#{number}}} {link}\n")
            };
            if listed + line.len() > most_links {
                let place = full[..at].chars().count();
                out.push_str(&format!("[{mark}] {} more links, from --from {place}\n", shown.len() - index));
                break;
            }
            listed += line.len();
            out.push_str(&line);
        }
    }
    out.push_str(&format!("--- end {mark}\n"));
    out
}

fn print(text: &str) -> Result<(), String> {
    // A reader that has seen enough may close the pipe, and that is fine.
    match io::stdout().write_all(text.as_bytes()).and_then(|()| io::stdout().flush()) {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        // ERROR_PIPE_NOT_CONNECTED: how a named pipe, which Git Bash uses, may say the same.
        #[cfg(windows)]
        Err(e) if e.raw_os_error() == Some(233) => Ok(()),
        Err(e) => Err(format!("cannot write: {e}")),
        Ok(()) => Ok(()),
    }
}

impl Scripts {
    fn none(note: &str) -> Scripts {
        Scripts {
            ran: false, note: note.to_string(), goes: String::new(), at: String::new(), results: String::new(), log: String::new(),
            snapshot: String::new(), failed: 0,
        }
    }
}

/// Runs the scripts of `page`, takes the steps, and puts what came of it in `view`. `part` is as for
/// `render`.
#[cfg(any(target_os = "linux", windows))]
fn run_scripts(page: &mut Page, part: &str, view: &mut View, ca_file: &str, session: &mut Session, started: Instant) -> Result<Scripts, String> {
    let stepped = !session.steps.is_empty();
    if !view.has_script && !stepped {
        return Ok(Scripts::none("the page has none"));
    }
    let js::Outcome { html, mut note, goes, at, status, results, log, snapshot, failed } =
        js::run(&page.url, &page.body, page.status, &page.home, ca_file, started, session)?;
    let mut scripts = Scripts { ran: false, note: String::new(), goes, at, results, log, snapshot, failed };
    let Some(html) = html else {
        note.push_str(", so this is the page without them");
        scripts.note = note;
        return Ok(scripts);
    };
    let length = |view: &View| view.text.trim().chars().count();
    let made = render(&html, part);
    let (before, after) = (length(view), length(&made));
    // They failed, whatever they say of themselves. After steps, or on another page, less text is no sign.
    if !stepped && scripts.at.is_empty() && before >= LITTLE_TEXT && after < before / 4 {
        note.push_str("; they took most of its text away, so this is the page without them");
        scripts.note = note;
        return Ok(scripts);
    }
    if after < LITTLE_TEXT && !stepped {
        note.push_str("; there is almost no text even so");
    }
    *view = made;
    page.status = status;
    scripts.ran = true;
    scripts.note = note;
    Ok(scripts)
}

/// The Content-Type of a file by the end of its name.
fn mime_of(name: &str) -> &'static str {
    let end = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match end.as_str() {
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "htm" | "html" => "text/html",
        "json" => "application/json",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "zip" => "application/zip",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        _ => "application/octet-stream",
    }
}

/// `FIELD=VALUE`, split at the first "=" that is not inside brackets, as in `input[name=q]=text`.
fn field_and_value(text: &str) -> Option<(&str, &str)> {
    let mut open = 0u32;
    for (at, c) in text.char_indices() {
        match c {
            '[' => open += 1,
            ']' => open = open.saturating_sub(1),
            '=' if open == 0 => {
                let (field, value) = (&text[..at], &text[at + 1..]);
                // "Email = a@b.c" is written with the spaces for the eye.
                let value = if field.ends_with(' ') { value.strip_prefix(' ').unwrap_or(value) } else { value };
                return Some((field.trim(), value));
            }
            _ => {}
        }
    }
    None
}

/// A step as --do says it.
fn step_of(text: &str) -> Result<Step, String> {
    let text = text.trim_start();
    let (kind, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let rest = rest.trim_start();
    let mut step = Step { kind: kind.to_string(), target: rest.trim_end().to_string(), value: Vec::new(), name: String::new(), mime: String::new() };
    let wrong = || format!("a step is click TEXT, fill FIELD=VALUE, press KEY, upload FIELD=PATH, open URL or wait TEXT, not \"{}\"", quoted(kind));
    match kind {
        "click" | "press" | "open" | "wait" if !step.target.is_empty() => {}
        "fill" => {
            let (field, value) = field_and_value(rest).ok_or_else(wrong)?;
            step.target = field.to_string();
            // A password need not stand on the command line. Only variables of Scry's own are read, so that
            // a step cannot be made to give away another secret.
            let value = match value.strip_prefix("env:").filter(|name| name.starts_with("SCRY_")) {
                Some(name) => std::env::var(name).map_err(|_| format!("the variable {} is not set", quoted(name)))?,
                None => value.to_string(),
            };
            step.value = value.into_bytes();
        }
        "upload" => {
            let (field, path) = field_and_value(rest).ok_or_else(wrong)?;
            step.target = field.to_string();
            let found = std::fs::canonicalize(path).map_err(|e| format!("cannot read the file to upload: {e}"))?;
            // Keys and passwords are kept in such places, and an agent can be talked into sending them.
            if found.components().any(|part| part.as_os_str().to_string_lossy().starts_with('.')) {
                return Err("a hidden file, or one in a hidden folder, is not uploaded".to_string());
            }
            // On Linux these hold what a running program knows, its environment too.
            if ["/proc", "/sys", "/dev"].iter().any(|root| found.starts_with(root)) {
                return Err("a file of the system is not uploaded".to_string());
            }
            // A pipe or a device could be read for ever.
            if !found.is_file() {
                return Err("only a regular file can be uploaded".to_string());
            }
            let file = std::fs::File::open(&found).map_err(|e| format!("cannot read the file to upload: {e}"))?;
            io::Read::read_to_end(&mut io::Read::take(file, MAX_UPLOAD + 1), &mut step.value).map_err(|e| format!("cannot read the file to upload: {e}"))?;
            if step.value.len() as u64 > MAX_UPLOAD {
                return Err("the file to upload is too large".to_string());
            }
            // Whoever has it is signed in.
            if step.value.starts_with(b"scry-session ") {
                return Err("a session file of Scry's is not uploaded".to_string());
            }
            step.name = std::path::Path::new(path).file_name().map_or_else(|| "file".to_string(), |name| name.to_string_lossy().into_owned());
            step.mime = mime_of(&step.name).to_string();
        }
        _ => return Err(wrong()),
    }
    if step.target.is_empty() {
        return Err(wrong());
    }
    Ok(step)
}

/// The origin that a URL of --allow, or the one that was typed, is of.
fn origin_of(url: &str) -> Result<Origin, String> {
    let target = split_url(url)?;
    Ok(Origin { https: target.https, authority: target.authority })
}

fn run() -> Result<(), String> {
    let usage = USAGE;
    let started = Instant::now();
    let mut with_scripts = false;
    let mut allow_private = false;
    let mut want = Want { show_links: false, log: false, meta: false, from: None, max: MAX_TEXT, find: String::new() };
    let mut session = Session::default();
    // The session file, and the file for the page as it is at the end. Empty without the flag.
    let mut session_file = String::new();
    let mut save = String::new();
    // What makes a page that was read count as a failure.
    let mut fail = false;
    let mut expect = String::new();
    let mut ca_file = None;
    // The flag that is waiting for its value.
    let mut flag = String::new();
    let mut url = None;
    for argument in std::env::args_os().skip(1) {
        let argument = argument.into_string().map_err(|_| "an argument is not UTF-8".to_string())?;
        // Nothing may follow the URL, so that text split into words cannot add a flag.
        if url.is_some() {
            return Err(usage.to_string());
        }
        match flag.as_str() {
            "--from" => want.from = Some(argument.parse::<usize>().map_err(|_| usage.to_string())?),
            "--max" => {
                want.max = argument.parse::<usize>().ok().filter(|max| (LEAST_TEXT..=MOST_TEXT).contains(max)).ok_or_else(|| usage.to_string())?
            }
            "--find" | "--expect" | "--session" | "--download" | "--save" if argument.trim().is_empty() => return Err(usage.to_string()),
            "--do" if session.steps.len() < MAX_STEPS => session.steps.push(step_of(&argument)?),
            "--do" => return Err("too many steps".to_string()),
            "--allow" => session.allow.push(origin_of(&argument)?),
            "--session" => session_file = argument.clone(),
            "--download" => session.download = argument.clone(),
            "--save" => save = argument.clone(),
            "--find" => want.find = argument.clone(),
            "--expect" => expect = argument.clone(),
            "--ca-file" => ca_file = Some(argument.clone()),
            _ => match argument.as_str() {
                "--help" => return print(&format!("{usage}\n")),
                "--js" | "--do" if cfg!(not(any(target_os = "linux", windows))) => return Err("--js and --do work on Linux and Windows only".to_string()),
                "--js" => with_scripts = true,
                "--allow-private" => allow_private = true,
                "--links" => want.show_links = true,
                "--meta" => want.meta = true,
                "--log" => want.log = true,
                "--insecure" => session.insecure = true,
                "--fail" => fail = true,
                "--from" | "--max" | "--find" | "--expect" | "--ca-file" | "--do" | "--allow" | "--session" | "--download" | "--save" => {
                    flag = argument.clone();
                    continue;
                }
                _ if argument.starts_with('-') => return Err(usage.to_string()),
                _ => url = Some(argument.clone()),
            },
        }
        flag.clear();
    }
    let Some(url) = url else {
        return Err(usage.to_string());
    };

    let ca_file = match ca_file.map_or_else(|| std::env::var("SCRY_CA_FILE"), Ok) {
        Ok(file) => file,
        Err(VarError::NotPresent) => String::new(),
        Err(VarError::NotUnicode(_)) => return Err("SCRY_CA_FILE is not UTF-8".to_string()),
    };

    session.app = !session.steps.is_empty() || !session_file.is_empty();
    // An app is used with its scripts.
    with_scripts |= session.app;
    if session.app {
        TOTAL.store(APP_SECS, Ordering::Relaxed);
    }
    if !session.download.is_empty() {
        MOST_REPLY.store(MAX_DOWNLOAD, Ordering::Relaxed);
    }
    session.typed = origin_of(&url)?;
    if !session_file.is_empty() {
        session.jar = web::Jar::load(&session_file)?;
    }

    let mut page = fetch(&url, allow_private, &ca_file, &mut session, started)?;
    let part = shell_safe(&escape(page.url.split_once('#').map_or("", |(_, part)| part)));
    let mut view = if page.is_html { render(&page.body, &part) } else { plain(&page.body) };
    let mut scripts = Scripts::none("");
    if with_scripts && page.is_html {
        #[cfg(any(target_os = "linux", windows))]
        {
            scripts = run_scripts(&mut page, &part, &mut view, &ca_file, &mut session, started)?;
        }
    } else if !session.steps.is_empty() {
        return Err("--do needs an HTML page".to_string());
    }
    if !session_file.is_empty() {
        session.jar.save(&session_file)?;
    }
    if !save.is_empty() {
        let shown = if scripts.snapshot.is_empty() { &page.body } else { &scripts.snapshot };
        std::fs::write(&save, shown).map_err(|e| format!("cannot write the file of --save: {e}"))?;
    }
    if want.meta && page.is_html {
        // In place of the text, so that --from, --max, --find and --expect work on it.
        view.text = metadata(&page, &view);
        view.links.clear();
        view.menus.clear();
    }
    let mark = nonce().map_err(|e| format!("no random mark: {e}"))?;
    print(&report(&url, &page, &view, &scripts, &mark, &want))?;
    if scripts.failed > 0 {
        return Err(format!("step {} could not be done", scripts.failed));
    }
    if fail && !(200..400).contains(&page.status) {
        return Err(format!("the status is {}", page.status));
    }
    if !expect.is_empty() && matches_of(&view.text, &expect, view.links.len(), page.is_html).is_empty() {
        return Err("the page does not say what --expect asks for".to_string());
    }
    Ok(())
}

fn main() -> ExitCode {
    // As the process that runs a page's scripts, or to try its jail. No other thread may have started.
    #[cfg(any(target_os = "linux", windows))]
    match std::env::args_os().nth(1) {
        Some(first) if first == "--js-worker" => js::serve(false),
        Some(first) if first == "--js-jail-test" => js::serve(true),
        _ => {}
    }
    // A name lookup has no time limit of its own, so this ends the program if nothing else has.
    std::thread::spawn(|| {
        let started = Instant::now();
        // The flags, which are read later, may give more time.
        while started.elapsed() < Duration::from_secs(total_secs() + 5) {
            std::thread::sleep(Duration::from_secs(1));
        }
        let _ = writeln!(io::stderr(), "scry: the server is too slow");
        std::process::exit(1);
    });
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            // Not eprintln!, which panics if stderr cannot be written.
            let _ = writeln!(io::stderr(), "scry: {message}");
            ExitCode::FAILURE
        }
    }
}
