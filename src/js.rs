//! Page scripts, for `--js` and `--do`. They run in QuickJS, in `../js/src/lib.rs`, in a process of its
//! own that has no network. Every URL they want is checked and fetched here, and so is every page that
//! they go to. That crate's functions carry no contract here, so a verdict takes it on trust that they are
//! safe to call.
//!
//! Without --do or --session a page gets GET and nothing else, as before. With them it is an app that is
//! used: it may also send other methods, headers of its own and cookies, but only from a page of an origin
//! that the user named to one that the user named. The named ones are the origin that was typed, the one
//! that it redirected to, and those of --allow.

use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::conn::Conn;
use super::web::{self, Place};
use super::{
    Home, MAX_REDIRECTS, Origin, Reply, Session, Target, escape, exchange, header, is_metadata, is_refused, is_text,
    is_public, media_type, resolve, split_url, status_of, time_left, total_secs, value_of,
};

// As in conn.rs: Rattle calls the crate through `js/engine.rt`, and rustc uses the crate itself.
#[cfg(not(feature = "cargo"))]
mod engine;
#[cfg(feature = "cargo")]
use scry_js as engine;

const MAX_REQUESTS: u32 = 300;
/// Bytes of all replies together. ponytail: those that come at once share what is left, so near the limit a
/// later script can take what an earlier one needed. Keep some back for the next in turn if pages get there.
const MAX_FETCHED: i64 = 32 << 20;
/// An app that is used may be larger, and what it hands out comes this way too.
const MAX_APP_FETCHED: i64 = 64 << 20;
/// How many of the scripts that the page names are fetched at once, and how many connections are kept.
const MAX_HELPERS: usize = 6;
const MAX_IDLE: usize = 32;
/// The longest that scripts may take, with and without steps to take, and what is kept of the time for
/// everything to print the page.
const MOST_MILLIS: u64 = 20_000;
const MOST_APP_MILLIS: u64 = 75_000;
const LAST_MILLIS: u64 = 2_000;
/// The most request and console lines that --log prints.
const MAX_LINES: usize = 200;
/// The most files that a page may hand out in one run, and their bytes together.
const MAX_FILES: u32 = 20;
const MAX_SAVED: u64 = 128 << 20;

/// What the scripts made of the page.
pub struct Outcome {
    /// The page as they left it, as HTML, unless they came to nothing.
    pub html: Option<String>,
    /// What to say about it, in Scry's own words: nothing here is from the page.
    pub note: String,
    /// Where a script wanted to go instead, or nothing. This is from the page.
    pub goes: String,
    /// The address that the page shows at the end, if it went somewhere, and the status that came with it.
    pub at: String,
    pub status: u32,
    /// What became of each step, and of what the page handed out, a line each. Partly from the page.
    pub results: String,
    /// The requests and the console, a line each. From the page and its servers.
    pub log: String,
    /// The page as it is at the end, to be opened in a browser.
    pub snapshot: String,
    /// The number of the step that could not be done, or 0.
    pub failed: u32,
}

/// This process is the engine, not Scry. With `test` it shows what the engine's jail refuses.
pub fn serve(test: bool) -> ! {
    engine::worker(test)
}

/// Why a script did not get what it asked for. It is told neither, as it could learn from that what is
/// on this network.
enum Failure {
    /// A browser would not have let it have that either.
    AsInBrowsers,
    /// It asked for more than a GET where that is not sent.
    Unsent,
    Here,
}

impl From<String> for Failure {
    fn from(_: String) -> Failure {
        Failure::Here
    }
}

/// Looks a name up. The system's own lookup has no time limit, and a name that a script chose must not
/// cost the page that is there already.
fn look_up(authority: &str, left: Duration) -> Result<Vec<SocketAddr>, Failure> {
    let (send, receive) = mpsc::channel();
    let authority = authority.to_string();
    std::thread::spawn(move || {
        let _ = send.send(authority.to_socket_addrs().map(|found| found.collect::<Vec<SocketAddr>>()));
    });
    receive.recv_timeout(left).map_err(|_| Failure::Here)?.map_err(|_| Failure::Here)
}

/// A connection that has no request under way.
struct Open {
    https: bool,
    authority: String,
    address: SocketAddr,
    conn: Conn,
}

/// The page that is loaded, which decides what its scripts may do. Scry keeps this itself, and takes no
/// word of the engine's for it.
#[derive(Clone)]
struct Doc {
    url: String,
    https: bool,
    authority: String,
    /// The host without its port, as cookies see it.
    name: String,
    /// What the Host header says.
    host: String,
    path: String,
}

impl Doc {
    fn new(url: &str) -> Result<Doc, String> {
        let Target { https, authority, name, host, path } = split_url(url)?;
        Ok(Doc { url: url.to_string(), https, authority, name, host, path })
    }

    fn origin(&self) -> String {
        format!("{}://{}", if self.https { "https" } else { "http" }, self.host)
    }
}

fn place<'a>(https: bool, host: &'a str, path: &'a str) -> Place<'a> {
    Place { https, host, path: path.split('?').next().unwrap_or("/") }
}

/// Fetches what the scripts of one page want. Its threads share it.
struct Fetcher {
    doc: Mutex<Doc>,
    home: Option<Home>,
    ca_file: String,
    started: Instant,
    /// What is left of `MAX_FETCHED`.
    allowance: Arc<AtomicI64>,
    idle: Mutex<Vec<Open>>,
    session: Mutex<Session>,
    /// The origins that the user named.
    mine: Vec<Origin>,
    seen: Mutex<Vec<String>>,
    /// Something other than a GET or a HEAD has been sent, so running again may do it again.
    sent: AtomicBool,
}

/// A script that the page names, to fetch before its turn.
struct Job {
    url: String,
    answer: Sender<Result<Answer, Failure>>,
}

struct Answer {
    status: u32,
    kind: String,
    url: String,
    /// The headers that scripts may read.
    head: String,
    body: Vec<u8>,
    binary: bool,
}

/// Where a page went.
enum Went {
    To { status: u32, kind: String, url: String, body: Vec<u8> },
    /// The page stays: a file that it handed out was saved, or was not asked to be. This says which.
    Saved(String),
    /// The page was not gone to, and this says why. Steps that were meant for it are not taken.
    Refused(String),
}

fn is_script(kind: &str) -> bool {
    let kind = media_type(kind);
    kind.ends_with("javascript") || kind.ends_with("ecmascript")
}

/// The header lines that a script may set, of those that it gave, as browsers choose. The others are
/// Scry's to write.
fn script_lines(given: &str) -> String {
    let mut lines = String::new();
    for line in given.split('\n') {
        let Some((name, value)) = line.split_once(':') else { continue };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        let token = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
        let ours = [
            "host", "content-length", "transfer-encoding", "connection", "keep-alive", "cookie", "cookie2", "origin", "referer",
            "user-agent", "accept-encoding", "upgrade", "expect", "te", "trailer", "via",
        ];
        if !token || value.contains(|c: char| c.is_control()) || ours.contains(&name.as_str()) {
            continue;
        }
        if name.starts_with("proxy-") || name.starts_with("sec-") || name.starts_with("access-control-") {
            continue;
        }
        lines.push_str(&format!("{name}: {value}\r\n"));
    }
    lines
}

/// The reply's headers but for those about cookies, which are not a script's to read.
fn readable(head: &str) -> String {
    let lines = head.lines().skip(1).filter(|line| value_of(line, "set-cookie").is_none() && value_of(line, "set-cookie2").is_none());
    lines.map(|line| format!("{line}\n")).collect()
}

impl Fetcher {
    fn doc(&self) -> Doc {
        self.doc.lock().unwrap().clone()
    }

    fn app(&self) -> bool {
        self.session.lock().unwrap().app
    }

    fn is_mine(&self, https: bool, authority: &str) -> bool {
        self.mine.iter().any(|origin| origin.https == https && origin.authority.eq_ignore_ascii_case(authority))
    }

    /// Whether the user named this origin with --allow, which lets it be a private address too.
    fn is_allowed(&self, target: &Target) -> bool {
        let session = self.session.lock().unwrap();
        session.allow.iter().any(|origin| origin.https == target.https && origin.authority.eq_ignore_ascii_case(&target.authority))
    }

    /// The addresses that a request may go to: each was checked for this very request. `at_home` stays
    /// true only as long as every hop of it has gone to where the user allowed a private address.
    fn addresses(&self, target: &Target, at_home: &mut bool) -> Result<Vec<SocketAddr>, Failure> {
        let doc = self.doc();
        // A page that a script went to, of an origin that the user did not name, gets into nothing.
        let trusted = !self.app() || self.is_mine(doc.https, &doc.authority);
        if let Some(home) = &self.home {
            if *at_home && trusted && !is_metadata(home.address.ip()) && target.https == home.https && target.authority.eq_ignore_ascii_case(&home.authority) {
                // The name is not looked up again, so it cannot lead to another address now.
                return Ok(vec![home.address]);
            }
        }
        // --allow opens private addresses only to a page that is on one itself: none from outside may get in.
        let named = *at_home && trusted && self.home.is_some() && self.is_allowed(target);
        if !named {
            *at_home = false;
        }
        let found = look_up(&target.authority, time_left(self.started)?)?;
        let fine = |address: &SocketAddr| !is_metadata(address.ip()) && (named || !is_refused(address.ip()));
        Ok(found.into_iter().filter(fine).collect())
    }

    /// An idle connection to the server of `target` at one of `addresses`. It is taken out of the list, so
    /// that nobody else uses it.
    fn take_idle(&self, target: &Target, addresses: &[SocketAddr]) -> Option<Open> {
        let mut idle = self.idle.lock().unwrap();
        loop {
            let at = idle.iter().position(|open| {
                open.https == target.https && open.authority.eq_ignore_ascii_case(&target.authority) && addresses.contains(&open.address)
            })?;
            let open = idle.remove(at);
            if open.conn.is_quiet() {
                return Some(open);
            }
        }
    }

    fn open(&self, target: &Target, addresses: &[SocketAddr]) -> Result<Open, Failure> {
        let insecure = self.session.lock().unwrap().insecure;
        for &address in addresses {
            if let Ok(socket) = TcpStream::connect_timeout(&address, time_left(self.started)?) {
                let allowance = Some(self.allowance.clone());
                // Without a certificate that holds only at a private address, where the user let us go.
                let unchecked = insecure && !is_public(address.ip());
                let conn = Conn::new(socket, target.https, &target.name, &self.ca_file, unchecked, allowance, time_left(self.started)?)?;
                return Ok(Open { https: target.https, authority: target.authority.clone(), address, conn });
            }
        }
        Err(Failure::Here)
    }

    /// One request to one of `addresses`, over an idle connection if there is one. Only a GET may be sent
    /// twice, so anything else takes a new connection.
    fn send(&self, method: &str, target: &Target, addresses: &[SocketAddr], lines: &str, body: &[u8]) -> Result<Reply, Failure> {
        if method != "GET" && method != "HEAD" {
            self.sent.store(true, Ordering::SeqCst);
        }
        if let Some(mut open) = self.take_idle(target, addresses).filter(|_| method == "GET") {
            let reply = exchange(&mut open.conn, method, target, lines, body, true, self.started);
            // One that the server gave up just then is no failure. The request is sent once more, over a new one.
            if !open.conn.is_gone() {
                return Ok(self.keep(open, reply?));
            }
        }
        let mut open = self.open(target, addresses)?;
        let reply = exchange(&mut open.conn, method, target, lines, body, true, self.started)?;
        Ok(self.keep(open, reply))
    }

    /// Keeps the connection for later, if the reply that came over it leaves it free.
    fn keep(&self, open: Open, reply: Reply) -> Reply {
        if reply.free {
            let mut idle = self.idle.lock().unwrap();
            if idle.len() >= MAX_IDLE {
                idle.remove(0);
            }
            idle.push(open);
        }
        reply
    }

    fn saw(&self, method: &str, url: &str, status: u32) {
        let mut seen = self.seen.lock().unwrap();
        if seen.len() < MAX_LINES {
            let status = if status == 0 { "no answer".to_string() } else { status.to_string() };
            seen.push(format!("{method} {url}: {status}"));
        }
    }

    /// Keeps the cookies that a reply sets, if the user named where it comes from.
    fn take_cookies(&self, target: &Target, head: &str) {
        if !self.is_mine(target.https, &target.authority) {
            return;
        }
        let mut session = self.session.lock().unwrap();
        if !session.app {
            return;
        }
        for line in head.lines().skip(1).filter_map(|line| value_of(line, "set-cookie")) {
            session.jar.take(line, &place(target.https, &target.name, &target.path), false);
        }
    }

    fn cookie_line(&self, target: &Target) -> String {
        let session = self.session.lock().unwrap();
        let cookies = if session.app { session.jar.cookies(&place(target.https, &target.name, &target.path), false) } else { String::new() };
        if cookies.is_empty() { cookies } else { format!("Cookie: {cookies}\r\n") }
    }

    /// What the page that is loaded may read of its cookies.
    fn script_cookies(&self) -> String {
        let doc = self.doc();
        let session = self.session.lock().unwrap();
        session.jar.cookies(&place(doc.https, &doc.name, &doc.path), true)
    }

    /// One request for a script of the page, following redirects, each hop checked on its own.
    fn request(&self, method: &str, start: &str, given: &str, body: &[u8]) -> Result<Answer, Failure> {
        let doc = self.doc();
        let origin = doc.origin();
        let first = split_url(start)?;
        let mut url = start.to_string();
        let mut method = method.to_string();
        let mut body = body;
        let mut at_home = true;
        for _ in 0..=MAX_REDIRECTS {
            if self.allowance.load(Ordering::SeqCst) <= 0 {
                return Err(Failure::Here);
            }
            let target = split_url(&url)?;
            // As in browsers, a page that came safely runs nothing that did not.
            if doc.https && !target.https {
                return Err(Failure::AsInBrowsers);
            }
            let same = target.https == doc.https && target.authority.eq_ignore_ascii_case(&doc.authority);
            // What the user named on both ends may say more than a plain GET.
            let full = self.app() && self.is_mine(doc.https, &doc.authority) && self.is_mine(target.https, &target.authority);
            if method != "GET" && method != "HEAD" && !full {
                return Err(Failure::Unsent);
            }
            let addresses = self.addresses(&target, &mut at_home)?;
            let mut lines = if full { script_lines(given) } else { String::new() };
            // As in browsers, what proves who is asking does not follow a redirect to another origin.
            if target.https != first.https || !target.authority.eq_ignore_ascii_case(&first.authority) {
                lines = lines.split_inclusive("\r\n").filter(|line| !line.starts_with("authorization: ")).collect();
            }
            if !lines.contains("accept: ") {
                lines.push_str("Accept: */*\r\n");
            }
            if !same || (method != "GET" && method != "HEAD") {
                lines.push_str(&format!("Origin: {origin}\r\n"));
            }
            if full {
                lines.push_str(&self.cookie_line(&target));
                if same {
                    lines.push_str(&format!("Referer: {}\r\n", doc.url.split('#').next().unwrap_or("")));
                }
            }
            let Reply { head, body: got, cut, .. } = self.send(&method, &target, &addresses, &lines, body)?;
            let status = status_of(&head)?;
            self.saw(&method, &url, status);
            self.take_cookies(&target, &head);
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                url = escape(&resolve(&url, header(&head, "location").ok_or(Failure::Here)?));
                if status < 307 && method != "HEAD" {
                    (method, body) = ("GET".to_string(), &[]);
                }
                continue;
            }
            let coded = |name: &str, fine: &str| header(&head, name).is_some_and(|c| !c.eq_ignore_ascii_case("identity") && !c.eq_ignore_ascii_case(fine));
            let kind = header(&head, "content-type").unwrap_or("").to_string();
            // Half a script must not run, nor half an answer be taken for all of it.
            if (cut && method != "HEAD") || coded("transfer-encoding", "chunked") || coded("content-encoding", "identity") {
                return Err(Failure::Here);
            }
            let binary = !(kind.is_empty() || is_text(&kind) || is_script(&kind));
            if binary && !self.app() {
                return Err(Failure::Here);
            }
            // As in browsers, what another origin sends is the page's to read only if that origin says so.
            // A script from there is run, not read.
            let allowed = header(&head, "access-control-allow-origin").is_some_and(|who| who == "*" || who == origin);
            if !same && !allowed && !is_script(&kind) {
                return Err(Failure::AsInBrowsers);
            }
            let head = if same && full { readable(&head) } else { String::new() };
            return Ok(Answer { status, kind, url, head, body: got, binary });
        }
        Err(Failure::Here)
    }

    fn save(&self, name: &str, data: &[u8]) -> String {
        let mut session = self.session.lock().unwrap();
        let folder = session.download.clone();
        if folder.is_empty() {
            return format!("the page hands out the file {} ({} bytes): --download DIR saves it", web::safe_name(name), data.len());
        }
        session.downloads += 1;
        session.downloaded = session.downloaded.saturating_add(data.len() as u64);
        if session.downloads > MAX_FILES || session.downloaded > MAX_SAVED {
            return "the page hands out more files than are saved in one run".to_string();
        }
        drop(session);
        match web::save_download(&folder, name, data) {
            Ok(path) => format!("saved {} bytes to {path}", data.len()),
            Err(why) => why,
        }
    }

    /// The way to another page, as a browser goes there: by a link, a form or a script.
    fn go(&self, method: &str, start: &str, content_type: &str, body: &[u8], save: &str) -> Result<Went, Failure> {
        let doc = self.doc();
        let from_mine = self.is_mine(doc.https, &doc.authority);
        let mut url = start.to_string();
        let mut method = method.to_string();
        let mut body = body;
        let mut at_home = true;
        for _ in 0..=MAX_REDIRECTS {
            let target = split_url(&url)?;
            let to_mine = self.is_mine(target.https, &target.authority);
            let plain = method == "GET";
            // A page of another origin is never loaded here: what is still to be filled in is not for it. The
            // flag that would allow it is not named, as the page chose where to go.
            if !(from_mine && to_mine) {
                let scheme = if target.https { "https" } else { "http" };
                let what = if plain { "not gone to" } else { "not sent" };
                return Ok(Went::Refused(format!("{what}: {method} {scheme}://{}, which is not an origin that was named", target.host)));
            }
            let addresses = self.addresses(&target, &mut at_home)?;
            let mut lines = "Accept: text/html,application/xhtml+xml,*/*;q=0.8\r\n".to_string();
            if !plain {
                let kind: String = content_type.chars().filter(|c| c.is_ascii() && !c.is_control()).collect();
                lines.push_str(&format!("Content-Type: {kind}\r\nOrigin: {}\r\n", doc.origin()));
                lines.push_str(&format!("Referer: {}\r\n", doc.url.split('#').next().unwrap_or("")));
            }
            lines.push_str(&self.cookie_line(&target));
            if !plain {
                self.sent.store(true, Ordering::SeqCst);
            }
            let mut open = self.open(&target, &addresses)?;
            let reply = exchange(&mut open.conn, &method, &target, &lines, body, true, self.started)?;
            let head = reply.head.as_str();
            let status = status_of(head)?;
            self.saw(&method, &url, status);
            self.take_cookies(&target, head);
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let next = escape(&resolve(&url, header(head, "location").ok_or(Failure::Here)?));
                url = next;
                if status < 307 {
                    (method, body) = ("GET".to_string(), &[]);
                }
                continue;
            }
            let coded = |name: &str, fine: &str| header(head, name).is_some_and(|c| !c.eq_ignore_ascii_case("identity") && !c.eq_ignore_ascii_case(fine));
            if coded("transfer-encoding", "chunked") || coded("content-encoding", "identity") {
                return Ok(Went::Refused("the page that it goes to is compressed, which is not supported yet".to_string()));
            }
            let kind = header(head, "content-type").unwrap_or("").to_string();
            let disposition = header(head, "content-disposition").unwrap_or("");
            let attached = disposition.trim().to_ascii_lowercase().starts_with("attachment");
            if !save.is_empty() || attached || !(kind.is_empty() || is_text(&kind)) {
                if reply.cut {
                    return Ok(Went::Refused("the file was too long, or came only in part, and was not saved".to_string()));
                }
                let mut name = web::file_name(disposition);
                if name.is_empty() {
                    name = save.to_string();
                }
                if name.is_empty() || name == "download" {
                    name = target.path.split('?').next().unwrap_or("").rsplit('/').next().unwrap_or("").to_string();
                }
                return Ok(Went::Saved(self.save(&name, &reply.body)));
            }
            let mut doc = self.doc.lock().unwrap();
            *doc = Doc::new(&url)?;
            return Ok(Went::To { status, kind, url, body: reply.body });
        }
        Err(Failure::Here)
    }

    /// The life of a thread that fetches scripts before their turn.
    fn help(&self, jobs: &Mutex<Receiver<Job>>) {
        loop {
            let next = jobs.lock().unwrap().recv();
            let Ok(job) = next else { return };
            let _ = job.answer.send(self.request("GET", &job.url, "", &[]));
        }
    }
}

/// "1 thing" or "2 things".
fn count(number: u32, one: &str, more: &str) -> String {
    format!("{number} {}", if number == 1 { one } else { more })
}

/// Runs the scripts of the page at `url`, whose text is `html`, and takes the steps of `session`.
pub fn run(url: &str, html: &str, status: u32, home: &Option<Home>, ca_file: &str, started: Instant, session: &mut Session) -> Result<Outcome, String> {
    let doc = Doc::new(url)?;
    let app = session.app;
    let most = if app { MOST_APP_MILLIS } else { MOST_MILLIS };
    let left = Duration::from_secs(total_secs()).saturating_sub(started.elapsed()).as_millis() as u64;
    let left = left.saturating_sub(LAST_MILLIS).min(most);
    // The scripts wait for each reply, so none may take longer than they have: what they had made of the
    // page by then would be lost. So this is the start that leaves only their time.
    let started = (Instant::now() + Duration::from_millis(left)).checked_sub(Duration::from_secs(total_secs())).unwrap_or(started);
    let mut plan = engine::plan(app);
    if app {
        let cookies = session.jar.cookies(&place(doc.https, &doc.name, &doc.path), true);
        engine::plan_state(&mut plan, &cookies, session.jar.storage(&doc.origin()));
    }
    for step in &session.steps {
        engine::plan_step(&mut plan, &step.kind, &step.target, &step.value, &step.name, &step.mime);
    }
    let landed = Origin { https: doc.https, authority: doc.authority.clone() };
    if !session.steps.is_empty() && !session.is_named(&landed) {
        return Err("the page redirected to an origin that was not named, so no step was taken there; without --do it shows where".to_string());
    }
    let mut mine: Vec<Origin> = session.allow.clone();
    mine.push(session.typed.clone());
    if session.is_named(&landed) {
        mine.push(landed);
    }
    let mut js = engine::start(url, html, left, &plan);
    let fetcher = Arc::new(Fetcher {
        doc: Mutex::new(doc),
        home: home.clone(),
        ca_file: ca_file.to_string(),
        started,
        allowance: Arc::new(AtomicI64::new(if app { MAX_APP_FETCHED } else { MAX_FETCHED })),
        idle: Mutex::new(Vec::new()),
        session: Mutex::new(std::mem::take(session)),
        mine,
        seen: Mutex::new(Vec::new()),
        sent: AtomicBool::new(false),
    });
    let outcome = follow(&mut js, &fetcher, status, started);
    // The helpers may still hold the fetcher, so the session is taken back out of it.
    *session = std::mem::take(&mut *fetcher.session.lock().unwrap());
    Ok(outcome)
}

/// Does what the engine asks for, until the page is ready.
fn follow(js: &mut engine::Js, fetcher: &Arc<Fetcher>, mut status: u32, started: Instant) -> Outcome {
    let (jobs, waiting) = mpsc::channel();
    let waiting = Arc::new(Mutex::new(waiting));
    let mut helpers = 0;
    // What the helpers fetch or have fetched, until its turn comes.
    let mut early: Vec<(String, Receiver<Result<Answer, Failure>>)> = Vec::new();
    let mut requests = 0;
    let mut failed = 0;
    let mut unsent = 0;
    let mut saved = String::new();
    let mut went = false;
    loop {
        let step = engine::next(js);
        match step {
            3 => break,
            4 => {
                let wanted = engine::url(js).to_string();
                // It is counted now, and not when its turn comes. One too many is refused then.
                if requests < MAX_REQUESTS {
                    requests += 1;
                    if helpers < MAX_HELPERS {
                        helpers += 1;
                        let (fetcher, waiting) = (fetcher.clone(), waiting.clone());
                        std::thread::spawn(move || fetcher.help(&waiting));
                    }
                    let (answer, later) = mpsc::channel();
                    let _ = jobs.send(Job { url: wanted.clone(), answer });
                    early.push((wanted, later));
                }
            }
            1 => {
                let wanted = engine::url(js).to_string();
                let method = engine::method(js).to_string();
                let mut answer = Err(Failure::Here);
                let ahead = early.iter().position(|(url, _)| method == "GET" && *url == wanted);
                if let Some(at) = ahead {
                    let left = Duration::from_secs(total_secs()).saturating_sub(started.elapsed());
                    answer = early.remove(at).1.recv_timeout(left).unwrap_or(Err(Failure::Here));
                } else {
                    requests += 1;
                    if requests <= MAX_REQUESTS {
                        answer = fetcher.request(&method, &wanted, engine::head(js), engine::body(js));
                    }
                }
                // What a browser would lack too is not missing from the page.
                match &answer {
                    Ok(answer) => failed += u32::from(answer.status >= 400 && !matches!(answer.status, 401 | 404 | 410)),
                    Err(Failure::AsInBrowsers) => {}
                    Err(Failure::Unsent) => unsent += 1,
                    Err(Failure::Here) => failed += 1,
                }
                let cookies = fetcher.script_cookies();
                match answer {
                    Ok(answer) => engine::reply(js, answer.status, &answer.kind, &answer.url, &answer.head, &cookies, &answer.body, answer.binary),
                    Err(_) => engine::reply(js, 0, "", "", "", "", b"", false),
                };
            }
            // Only an app goes anywhere, sets cookies or hands out files: what else the engine says of it is refused.
            5 if !fetcher.app() || requests >= MAX_REQUESTS => {
                engine::reply(js, 0, "", "", "", "", b"the page was not gone to", true);
            }
            5 => {
                requests += 1;
                let doc = fetcher.doc();
                fetcher.session.lock().unwrap().jar.keep(&doc.origin(), engine::storage(js));
                let (method, url) = (engine::method(js).to_string(), engine::url(js).to_string());
                let gone = fetcher.go(&method, &url, engine::head(js), engine::body(js), engine::name(js));
                match gone {
                    Ok(Went::To { status: new, kind, url, body }) => {
                        (status, went) = (new, true);
                        let doc = fetcher.doc();
                        let storage = fetcher.session.lock().unwrap().jar.storage(&doc.origin()).to_string();
                        let cookies = fetcher.script_cookies();
                        // Of the new page, what its origin kept takes the place of the headers.
                        engine::reply(js, new, &kind, &url, &storage, &cookies, &body, false);
                    }
                    // With a status of 0, `binary` says that the page that was meant did not come.
                    Ok(Went::Saved(line)) => {
                        engine::reply(js, 0, "", "", "", "", line.as_bytes(), false);
                    }
                    Ok(Went::Refused(why)) => {
                        engine::reply(js, 0, "", "", "", "", why.as_bytes(), true);
                    }
                    Err(_) => {
                        engine::reply(js, 0, "", "", "", "", b"the page that it goes to could not be read, or was refused", true);
                    }
                }
            }
            6 => {
                let doc = fetcher.doc();
                if fetcher.app() && fetcher.is_mine(doc.https, &doc.authority) {
                    fetcher.session.lock().unwrap().jar.take(engine::head(js), &place(doc.https, &doc.name, &doc.path), true);
                }
            }
            7 if !fetcher.app() => {}
            7 => {
                let line = fetcher.save(engine::name(js), engine::body(js));
                saved.push_str(&line);
                saved.push('\n');
            }
            _ => {
                let seen = fetcher.seen.lock().unwrap().join("\n");
                let mut note = engine::failure(js).to_string();
                if fetcher.sent.load(Ordering::SeqCst) {
                    note.push_str("; something had been sent by then, so see whether it took effect before doing it again");
                }
                return Outcome {
                    html: None, note, goes: String::new(), at: String::new(), status,
                    results: saved, log: seen, snapshot: String::new(), failed: u32::from(!fetcher.session.lock().unwrap().steps.is_empty()),
                };
            }
        }
    }
    let app = fetcher.app();
    let doc = fetcher.doc();
    if app {
        fetcher.session.lock().unwrap().jar.keep(&doc.origin(), engine::storage(js));
    }
    let mut lacks = Vec::new();
    let missed = engine::missed(js);
    if missed & 64 != 0 {
        lacks.push("scripts were still at work when time ran out".to_string());
    }
    if unsent > 0 && app {
        lacks.push(format!("{} not sent, as more than a GET goes only between origins that were named", count(unsent, "request", "requests")));
    } else if unsent > 0 {
        lacks.push(format!("{} not sent, as scry sends only GET", count(unsent, "request", "requests")));
    }
    if failed > 0 {
        // Those that were not sent are told of above, and are not among these.
        lacks.push(format!("{failed} of {} failed", count(requests.saturating_sub(unsent), "request", "requests")));
    }
    let errors = engine::errors(js);
    if errors > 0 {
        lacks.push(count(errors, "script error", "script errors"));
    }
    let kinds = ["live connections", "background workers", "drawings", "frames", "the deepest parts", "headers that its scripts set"];
    let kinds: Vec<&str> = kinds.into_iter().enumerate().filter(|&(bit, _)| missed & (1 << bit) != 0).map(|(_, kind)| kind).collect();
    if !kinds.is_empty() {
        lacks.push(format!("scry leaves out {}", kinds.join(", ")));
    }
    let note = if lacks.is_empty() {
        format!("run, {}", count(requests.saturating_sub(unsent), "request", "requests"))
    } else {
        format!("run, but parts of the page may be missing: {}", lacks.join("; "))
    };
    let mut log = fetcher.seen.lock().unwrap().join("\n");
    if !log.is_empty() {
        log.push('\n');
    }
    log.push_str(engine::log(js));
    // A script can change the address that is shown without going anywhere.
    // It is printed as Scry's own word, so one of another origin is not taken from the engine.
    let told = engine::at(js);
    let shown = if Doc::new(told).is_ok_and(|told| told.origin() == doc.origin()) { told } else { "" };
    let changed = went || (app && !shown.is_empty() && shown != doc.url);
    let at = if changed { if shown.is_empty() { doc.url.clone() } else { shown.to_string() } } else { String::new() };
    let mut results = engine::results(js).to_string();
    results.push_str(&saved);
    Outcome {
        html: Some(engine::dom(js).to_string()),
        note,
        goes: engine::goes(js).to_string(),
        at,
        status,
        results,
        log,
        snapshot: engine::snapshot(js).to_string(),
        failed: engine::failed(js),
    }
}
