//! Runs a page's scripts: QuickJS, over linkedom, in a process of its own. That process jails itself
//! before it reads the page. From then on it has no network, no files and no other processes, and
//! nothing but its two pipes. It asks for each URL over them, and Scry decides and fetches (`src/js.rs`).
//! Steps that act on the page (`dom/act.js`) are taken here too, and so is the way from one page to the next.
//!
//! Scry's side is plain calls with no callbacks: a Rattle program that foreign code calls back into
//! gets no proof verdict. The engine's side is taken over in the worst case, so Scry's side believes
//! nothing it says.

use std::cell::{Cell, RefCell};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::rc::Rc;
use std::time::{Duration, Instant};

use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::context::EvalOptions;
use rquickjs::{Array, Context, Ctx, Exception, Function, Module, Object, Runtime, Value};

#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(windows, path = "windows.rs")]
mod os;

const BUNDLE: &str = include_str!("../dom/bundle.js");
const MAX_URL: usize = 7000;
/// More than Scry reads of a reply, even if every byte of it became a U+FFFD.
const MAX_BODY: usize = 64 << 20;
const MAX_DOM: usize = 8 << 20;
/// The headers of one request or reply, and the cookies of a page.
const MAX_HEAD: usize = 64 << 10;
/// What scripts keep in localStorage and sessionStorage.
const MAX_STORAGE: usize = 2 << 20;
const MAX_LOG_LINES: usize = 200;
const MAX_LOG_LINE: usize = 500;
/// How long past its own limit a worker may live before it is killed. It needs some of it to write out
/// what there is of the page.
const GRACE_MS: u64 = 4500;
/// What scripts may use of memory.
const MEMORY: u64 = 512 << 20;
/// The page's scripts were still at work when their time was up: the last bit of what `missed` gives,
/// after those that `dom/shim.js` sets.
const LATE: u32 = 1 << 6;
/// How many pages one call may go through.
const MAX_PAGES: u32 = 12;
/// How far the page's own time may run for what a step is about to turn up, in milliseconds.
const STEP_MS: f64 = 10_000.0;
/// And after a step that was taken, which leaves a message that soon goes away still there to be read.
const SETTLE_MS: f64 = 2_500.0;

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

/// One header line of the pipe protocol, bounded whatever the other side sends.
fn read_line(from: &mut impl BufRead) -> io::Result<String> {
    let mut line = Vec::new();
    from.take(8192).read_until(b'\n', &mut line)?;
    if line.is_empty() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if line.pop() != Some(b'\n') {
        return Err(bad("a line is too long"));
    }
    String::from_utf8(line).map_err(|_| bad("a line is not UTF-8"))
}

/// Whether `url` may be on a header line.
fn is_plain(url: &str) -> bool {
    url.len() <= MAX_URL && url.bytes().all(|b| b.is_ascii_graphic())
}

/// The words of a header line that are numbers.
fn numbers<const N: usize>(words: [&str; N]) -> io::Result<[usize; N]> {
    let mut out = [0; N];
    for (number, word) in out.iter_mut().zip(words) {
        *number = word.parse().map_err(|_| bad("not a number"))?;
    }
    Ok(out)
}

fn read_block(from: &mut impl Read, length: usize, most: usize) -> io::Result<String> {
    if length > most {
        return Err(bad("a block is too long"));
    }
    let mut block = vec![0; length];
    from.read_exact(&mut block)?;
    Ok(String::from_utf8_lossy(&block).into_owned())
}

// ---- Scry's side ---------------------------------------------------------------------------------

/// One step of `--do`.
struct Step {
    kind: String,
    target: String,
    value: Vec<u8>,
    /// For a file that is uploaded: its name and its Content-Type.
    name: String,
    mime: String,
}

/// What the engine is to do with the page besides running its scripts.
pub struct Plan {
    /// The page is an app that is used: it may send what it wants, and Scry goes where it goes.
    app: bool,
    cookie: String,
    storage: String,
    steps: Vec<Step>,
}

pub fn plan(app: bool) -> Plan {
    Plan { app, cookie: String::new(), storage: String::new(), steps: Vec::new() }
}

/// The cookies that the page's scripts may read, and what an earlier run left in its storage.
pub fn plan_state(plan: &mut Plan, cookie: &str, storage: &str) {
    plan.cookie = cookie.to_string();
    plan.storage = storage.to_string();
}

pub fn plan_step(plan: &mut Plan, kind: &str, target: &str, value: &[u8], name: &str, mime: &str) {
    let (kind, target, name, mime) = (kind.to_string(), target.to_string(), name.to_string(), mime.to_string());
    plan.steps.push(Step { kind, target, value: value.to_vec(), name, mime });
}

pub struct Js {
    child: Option<(os::Process, Box<dyn Write>, BufReader<Box<dyn Read>>)>,
    method: String,
    url: String,
    head: String,
    body: Vec<u8>,
    name: String,
    dom: String,
    goes: String,
    at: String,
    storage: String,
    log: String,
    results: String,
    snapshot: String,
    errors: u32,
    missed: u32,
    failed: u32,
    failure: &'static str,
}

fn spawn(url: &str, html: &str, millis: u64, plan: &Plan) -> io::Result<(os::Process, Box<dyn Write>, BufReader<Box<dyn Read>>)> {
    let (process, mut input, output) = os::spawn(millis + GRACE_MS)?;
    let mut job = format!(
        "JOB {} {} {} {millis} {} {} {} {}\n{url}{html}{}{}",
        std::process::id(), url.len(), html.len(), u8::from(plan.app), plan.cookie.len(), plan.storage.len(), plan.steps.len(),
        plan.cookie, plan.storage,
    )
    .into_bytes();
    for step in &plan.steps {
        let head = format!("P {} {} {} {} {}\n", step.kind.len(), step.target.len(), step.value.len(), step.name.len(), step.mime.len());
        for part in [head.as_bytes(), step.kind.as_bytes(), step.target.as_bytes(), &step.value, step.name.as_bytes(), step.mime.as_bytes()] {
            job.extend_from_slice(part);
        }
    }
    // One that could not jail itself is gone already. `next` finds that out, and why.
    let _ = input.write_all(&job);
    Ok((process, input, BufReader::new(output)))
}

/// Starts the worker on the page at `url` whose text is `html`, to finish within `millis`.
pub fn start(url: &str, html: &str, millis: u64, plan: &Plan) -> Js {
    let child = spawn(url, html, millis, plan).ok();
    let text = String::new;
    Js {
        child, method: text(), url: text(), head: text(), body: Vec::new(), name: text(), dom: text(), goes: text(),
        at: text(), storage: text(), log: text(), results: text(), snapshot: text(), errors: 0, missed: 0, failed: 0,
        failure: "not run, as no process for them could be started",
    }
}

fn read_bytes(from: &mut impl Read, length: usize, most: usize) -> io::Result<Vec<u8>> {
    if length > most {
        return Err(bad("a block is too long"));
    }
    let mut block = vec![0; length];
    from.read_exact(&mut block)?;
    Ok(block)
}

fn is_method(method: &str) -> bool {
    // TRACE would echo the cookies that scripts may not read back to them, as in browsers none is sent.
    let barred = ["TRACE", "TRACK", "CONNECT"].contains(&method);
    !barred && !method.is_empty() && method.len() <= 16 && method.bytes().all(|b| b.is_ascii_uppercase())
}

/// Waits for the worker, and gives what it says: 1 it wants `url` with `method`, `head` and `body`; 3 the
/// page is ready; 4 it is going to want the script at `url` and waits for no reply yet; 5 the page goes to
/// `url`, with `head` as the Content-Type of `body`, to be saved as `name` if that is not empty; 6 a script
/// set the cookie `head`; 7 the page hands out `body` to be saved as `name`; and 0 it failed. Anything else
/// that it says is a failure too.
pub fn next(js: &mut Js) -> u32 {
    let Some((process, _, output)) = &mut js.child else { return 0 };
    let mut step = || -> io::Result<u32> {
        let line = read_line(output)?;
        let words: Vec<&str> = line.split(' ').collect();
        match words[..] {
            ["F", method, url, head, body] if is_plain(url) && is_method(method) => {
                let [head, body] = numbers([head, body])?;
                (js.method, js.url) = (method.to_string(), url.to_string());
                js.head = read_block(output, head, MAX_HEAD)?;
                js.body = read_bytes(output, body, MAX_BODY)?;
                Ok(1)
            }
            ["S", url] if is_plain(url) => {
                js.url = url.to_string();
                Ok(4)
            }
            ["N", method, url, kind, body, name, storage] if is_plain(url) && is_method(method) => {
                let [kind, body, name, storage] = numbers([kind, body, name, storage])?;
                (js.method, js.url) = (method.to_string(), url.to_string());
                js.head = read_block(output, kind, 200)?;
                js.body = read_bytes(output, body, MAX_BODY)?;
                js.name = read_block(output, name, 300)?;
                js.storage = read_block(output, storage, MAX_STORAGE)?;
                Ok(5)
            }
            ["K", cookie] => {
                let [cookie] = numbers([cookie])?;
                js.head = read_block(output, cookie, MAX_HEAD)?;
                Ok(6)
            }
            ["W", name, body] => {
                let [name, body] = numbers([name, body])?;
                js.name = read_block(output, name, 300)?;
                js.body = read_bytes(output, body, MAX_BODY)?;
                Ok(7)
            }
            ["D", errors, missed, failed, goes, dom, at, storage, log, results, snapshot] => {
                let [errors, missed, failed, goes, dom] = numbers([errors, missed, failed, goes, dom])?;
                let [at, storage, log, results, snapshot] = numbers([at, storage, log, results, snapshot])?;
                (js.errors, js.missed, js.failed) = (errors as u32, missed as u32, failed as u32);
                js.goes = read_block(output, goes, MAX_URL)?;
                js.dom = read_block(output, dom, MAX_DOM)?;
                js.at = read_block(output, at, MAX_URL)?;
                js.storage = read_block(output, storage, MAX_STORAGE)?;
                js.log = read_block(output, log, MAX_LOG_LINES * (MAX_LOG_LINE * 4 + 1))?;
                js.results = read_block(output, results, MAX_HEAD)?;
                js.snapshot = read_block(output, snapshot, MAX_DOM)?;
                Ok(3)
            }
            _ => Err(bad("it sent something else")),
        }
    };
    step().unwrap_or_else(|e| {
        // Only one that has closed its pipe is about to end by itself.
        let eof = e.kind() == io::ErrorKind::UnexpectedEof;
        if !eof {
            process.kill();
        }
        js.failure = process.end(eof);
        0
    })
}

pub fn method(js: &Js) -> &str {
    &js.method
}

pub fn url(js: &Js) -> &str {
    &js.url
}

pub fn head(js: &Js) -> &str {
    &js.head
}

pub fn body(js: &Js) -> &[u8] {
    &js.body
}

pub fn name(js: &Js) -> &str {
    &js.name
}

/// The page as its scripts left it, as HTML.
pub fn dom(js: &Js) -> &str {
    &js.dom
}

/// Where a script wanted to take the reader instead, or nothing.
pub fn goes(js: &Js) -> &str {
    &js.goes
}

/// The address that the page shows at the end.
pub fn at(js: &Js) -> &str {
    &js.at
}

/// What the page keeps in localStorage and sessionStorage.
pub fn storage(js: &Js) -> &str {
    &js.storage
}

/// What the page said on its console, and what failed in its scripts, a line each.
pub fn log(js: &Js) -> &str {
    &js.log
}

/// What became of each step, a line each.
pub fn results(js: &Js) -> &str {
    &js.results
}

/// The whole page, to be opened in a browser.
pub fn snapshot(js: &Js) -> &str {
    &js.snapshot
}

/// How many times a script failed.
pub fn errors(js: &Js) -> u32 {
    js.errors
}

/// What the page asked for that there is not here, one bit each.
pub fn missed(js: &Js) -> u32 {
    js.missed
}

/// The number of the step that could not be done, or 0.
pub fn failed(js: &Js) -> u32 {
    js.failed
}

/// What became of the scripts, when `next` gave 0.
pub fn failure(js: &Js) -> &str {
    js.failure
}

/// Answers the last request, or says what the page that was gone to is. A `status` of 0 is a refusal, and
/// after a 5 from `next` means that the page stays, with `body` saying why. `head` holds the reply's other
/// headers, `cookie` what the page may now read of its cookies, and `binary` that the body is not text.
#[allow(clippy::too_many_arguments)]
pub fn reply(js: &mut Js, status: u32, kind: &str, url: &str, head: &str, cookie: &str, body: &[u8], binary: bool) -> bool {
    let Some((_, input, _)) = &mut js.child else { return false };
    let mut kind: String = kind.chars().filter(|c| c.is_ascii() && !c.is_control()).collect();
    kind.truncate(200);
    let line = format!("R {status} {} {} {} {} {} {}\n{kind}{url}{head}{cookie}", kind.len(), url.len(), head.len(), cookie.len(), body.len(), u8::from(binary));
    input.write_all(line.as_bytes()).and_then(|()| input.write_all(body)).and_then(|()| input.flush()).is_ok()
}

impl Drop for Js {
    fn drop(&mut self) {
        if let Some((process, _, _)) = &mut self.child {
            process.kill();
            let _ = process.end(false);
        }
    }
}

// ---- the worker -----------------------------------------------------------------------------------

thread_local! {
    /// How many times a script has failed.
    static ERRORS: Cell<u32> = const { Cell::new(0) };
    /// What the console said, and what failed.
    static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// The address of the page that is loaded.
    static PAGE: RefCell<String> = const { RefCell::new(String::new()) };
    /// What went wrong since the step that is being taken began.
    static TROUBLE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// For whoever works on this: only a build with debug assertions prints it.
fn debug(text: &str) {
    if cfg!(debug_assertions) {
        eprintln!("{}", &text[..text.floor_char_boundary(600)]);
    }
}

/// One line of `text`, short enough to keep.
fn line_of(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(MAX_LOG_LINE).collect()
}

fn note(text: &str) {
    LOG.with_borrow_mut(|lines| {
        if lines.len() < MAX_LOG_LINES {
            lines.push(line_of(text));
        }
    });
}

fn trouble(text: &str) {
    TROUBLE.with_borrow_mut(|lines| {
        if lines.len() < 3 {
            lines.push(line_of(text.lines().next().unwrap_or("")).chars().take(160).collect());
        }
    });
}

/// Whether `url` is on the site of the page that is loaded: the same host, or two names under one, such
/// as app. and api. What fails there is told of with a step, and what fails at an advertiser's is not.
fn is_own_site(url: &str) -> bool {
    let site = |url: &str| {
        let host = url::Url::parse(url).ok()?.host_str()?.to_string();
        let address = host.starts_with('[') || host.parse::<std::net::IpAddr>().is_ok();
        let mut last: Vec<&str> = host.rsplit('.').take(if address { usize::MAX } else { 2 }).collect();
        last.reverse();
        Some(last.join("."))
    };
    PAGE.with_borrow(|page| site(url).is_some_and(|this| Some(this) == site(page)))
}

/// A script failed.
fn failed_script(text: &str) {
    ERRORS.set(ERRORS.get().saturating_add(1));
    let first = format!("script error: {}", text.lines().next().unwrap_or(""));
    note(&first);
    trouble(&first);
    debug(text);
}

struct Fetched {
    status: u32,
    kind: String,
    url: String,
    head: String,
    cookie: String,
    body: String,
    binary: bool,
}

/// Tells Scry that the script at `url` will be asked for, so that it can fetch that by then.
fn announce(url: &str) {
    if is_plain(url) {
        // Without Scry there is nothing left to do. `ask` finds that out.
        let _ = writeln!(io::stdout(), "S {url}");
    }
}

/// Sends a message to Scry: a line, and the blocks whose lengths it names.
fn tell(line: &str, blocks: &[&[u8]]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{line}")?;
    for block in blocks {
        out.write_all(block)?;
    }
    out.flush()
}

/// Reads Scry's answer. Without Scry there is nothing left to do.
fn answer() -> Fetched {
    let read = || -> io::Result<Fetched> {
        let mut input = io::stdin().lock();
        let line = read_line(&mut input)?;
        let words: Vec<&str> = line.split(' ').collect();
        let ["R", status, kind, address, head, cookie, body, binary] = words[..] else { return Err(bad("not a reply")) };
        let [status, kind, address, head, cookie, body, binary] = numbers([status, kind, address, head, cookie, body, binary])?;
        Ok(Fetched {
            status: status as u32,
            kind: read_block(&mut input, kind, MAX_URL)?,
            url: read_block(&mut input, address, MAX_URL)?,
            // For a page that is gone to, this is what its origin kept in its storage.
            head: read_block(&mut input, head, MAX_STORAGE)?,
            cookie: read_block(&mut input, cookie, MAX_HEAD)?,
            // Bytes that are not text travel as one character each.
            body: if binary == 1 {
                read_bytes(&mut input, body, MAX_BODY)?.into_iter().map(char::from).collect()
            } else {
                read_block(&mut input, body, MAX_BODY)?
            },
            binary: binary == 1,
        })
    };
    read().unwrap_or_else(|_| std::process::exit(3))
}

/// The bytes that a script gave as a string with one character for each.
fn bytes_of(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u32 as u8).collect()
}

/// Has Scry fetch `url`. A `status` of 0 is a refusal.
fn ask(method: &str, url: &str, head: &str, body: &[u8]) -> Fetched {
    let refused = || Fetched { status: 0, kind: String::new(), url: String::new(), head: String::new(), cookie: String::new(), body: String::new(), binary: false };
    if !is_plain(url) || !is_method(method) || head.len() > MAX_HEAD || body.len() > MAX_BODY {
        failed_script("not a request that can be made");
        return refused();
    }
    if tell(&format!("F {method} {url} {} {}", head.len(), body.len()), &[head.as_bytes(), body]).is_err() {
        std::process::exit(3);
    }
    let got = answer();
    debug(&format!("{method} {url}: {} {}, {} bytes", got.status, got.kind, got.body.len()));
    if got.status == 0 || got.status >= 400 {
        let what = if got.status == 0 { "was not answered".to_string() } else { format!("\u{2192} {}", got.status) };
        note(&format!("{method} {url} {what}"));
        if is_own_site(url) {
            trouble(&format!("{method} {} {what}", url.split('?').next().unwrap_or(url)));
        }
    }
    got
}

struct Urls;

impl Resolver for Urls {
    fn resolve<'js>(&mut self, ctx: &Ctx<'js>, base: &str, name: &str, _: Option<ImportAttributes<'js>>) -> rquickjs::Result<String> {
        if let Ok(Some(mapped)) = ctx.globals().get::<_, Function>("__mapped").and_then(|map| map.call::<_, Option<String>>((name, base))) {
            return Ok(mapped);
        }
        let relative = name.starts_with('/') || name.starts_with('.') || name.contains("://");
        let base = url::Url::parse(base);
        match (relative, base.and_then(|base| base.join(name))) {
            (true, Ok(joined)) => Ok(joined.into()),
            _ => Err(Exception::throw_type(ctx, &format!("cannot resolve the module {name}"))),
        }
    }
}

struct Modules;

/// `text` as the inside of a JavaScript string.
fn quoted(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn is_script(kind: &str) -> bool {
    let kind = kind.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    kind.ends_with("javascript") || kind.ends_with("ecmascript")
}

impl Loader for Modules {
    fn load<'js>(&mut self, ctx: &Ctx<'js>, name: &str, _: Option<ImportAttributes<'js>>) -> rquickjs::Result<Module<'js, rquickjs::module::Declared>> {
        let got = ask("GET", name, "", b"");
        let fail = |why: String| Exception::throw_type(ctx, &why);
        let source = if got.status != 200 {
            return Err(fail(format!("module {name}: status {}", got.status)));
        } else if got.kind.contains("json") {
            format!("export default JSON.parse(\"{}\");", quoted(&got.body))
        } else if is_script(&got.kind) {
            got.body
        } else {
            return Err(fail(format!("module {name} is {}, not a script", got.kind)));
        };
        let module = Module::declare(ctx.clone(), name, source)?;
        module.meta()?.set("url", name)?;
        Ok(module)
    }
}

fn host_fetch<'js>(ctx: Ctx<'js>, method: String, url: String, head: String, body: String) -> rquickjs::Result<Array<'js>> {
    let got = ask(&method, &url, &head, &bytes_of(&body));
    let out = Array::new(ctx)?;
    out.set(0, got.status)?;
    out.set(1, got.url)?;
    out.set(2, got.kind)?;
    out.set(3, got.body)?;
    out.set(4, got.head)?;
    out.set(5, got.cookie)?;
    out.set(6, got.binary)?;
    Ok(out)
}

/// A script set a cookie.
fn host_cookie(line: String) {
    if line.len() <= MAX_HEAD && tell(&format!("K {}", line.len()), &[line.as_bytes()]).is_err() {
        std::process::exit(3);
    }
}

/// The page hands out a file.
fn host_save(name: String, bytes: String) {
    let name: String = name.chars().filter(|c| !c.is_control()).take(70).collect();
    let bytes = bytes_of(&bytes);
    if bytes.len() <= MAX_BODY && tell(&format!("W {} {}", name.len(), bytes.len()), &[name.as_bytes(), &bytes]).is_err() {
        std::process::exit(3);
    }
}

fn host_url(input: String, base: String) -> Option<Vec<String>> {
    let url = if base.is_empty() { url::Url::parse(&input) } else { url::Url::parse(&base).and_then(|b| b.join(&input)) }.ok()?;
    let prefixed = |mark: char, part: Option<&str>| part.filter(|p| !p.is_empty()).map(|p| format!("{mark}{p}")).unwrap_or_default();
    Some(vec![
        url.as_str().to_string(),
        format!("{}:", url.scheme()),
        url.username().to_string(),
        url.password().unwrap_or("").to_string(),
        url.host_str().unwrap_or("").to_string(),
        url.port().map(|p| p.to_string()).unwrap_or_default(),
        url.path().to_string(),
        prefixed('?', url.query()),
        prefixed('#', url.fragment()),
    ])
}

fn host_random(length: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; length.min(65536)];
    os::random(&mut bytes);
    bytes
}

fn explain(ctx: &Ctx<'_>, error: rquickjs::Error) -> String {
    if !matches!(error, rquickjs::Error::Exception) {
        return error.to_string();
    }
    describe(ctx.catch())
}

fn describe(value: Value<'_>) -> String {
    if let Some(e) = value.as_object().and_then(|o| Exception::from_object(o.clone())) {
        return format!("{}\n{}", e.message().unwrap_or_default(), e.stack().unwrap_or_default());
    }
    value.get::<rquickjs::Coerced<String>>().map(|c| c.0).unwrap_or_else(|_| "an unprintable error".to_string())
}

/// Runs the promise jobs. One that throws is counted, and the rest still run.
fn jobs(ctx: &Ctx<'_>) {
    while let Err(error) = ctx.drain_jobs() {
        failed_script(&error.into_value(ctx).map(describe).unwrap_or_else(|e| e.to_string()));
    }
}

/// Runs the next script that another one has added to the page. Gives false when there is none.
fn run_added(ctx: &Ctx<'_>) -> rquickjs::Result<bool> {
    let globals = ctx.globals();
    let Some(script) = globals.get::<_, Function>("__nextScript")?.call::<_, Option<Array>>(())? else {
        return Ok(false);
    };
    let (module, url, text): (bool, String, Option<String>) = (script.get(0)?, script.get(1)?, script.get(2)?);
    let ok = run_script(ctx, module, &url, text);
    globals.get::<_, Function>("__done")?.call::<_, ()>((ok,))?;
    Ok(true)
}

/// Runs what is queued, until nothing is, or time is up: then it gives false.
fn drain(ctx: &Ctx<'_>, virtual_limit: f64, deadline: Instant) -> rquickjs::Result<bool> {
    let tick: Function = ctx.globals().get("__tick")?;
    loop {
        jobs(ctx);
        if Instant::now() > deadline {
            return Ok(false);
        }
        if run_added(ctx)? {
            continue;
        }
        match tick.call::<_, bool>((virtual_limit,)) {
            Ok(true) => {}
            Ok(false) => return Ok(true),
            Err(e) => failed_script(&explain(ctx, e)),
        }
    }
}

fn run_script(ctx: &Ctx<'_>, module: bool, url: &str, text: Option<String>) -> bool {
    let source = match text {
        Some(text) => text,
        None => {
            let got = ask("GET", url, "", b"");
            if got.status != 200 || (module && !is_script(&got.kind)) {
                return false;
            }
            got.body
        }
    };
    let result = if module {
        Module::declare(ctx.clone(), url, source).and_then(|m| {
            m.meta()?.set("url", url.split('#').next().unwrap_or(url))?;
            m.eval().map(drop)
        })
    } else {
        let mut options = EvalOptions::default();
        options.strict = false;
        options.filename = Some(url.to_string());
        ctx.eval_with_options::<(), _>(source, options)
    };
    jobs(ctx);
    match result {
        Ok(()) => true,
        Err(e) => {
            failed_script(&format!("{url}: {}", explain(ctx, e)));
            false
        }
    }
}

/// What a page's scripts left behind.
struct Left {
    dom: String,
    goes: String,
    at: String,
    storage: String,
    snapshot: String,
    missed: u32,
}

/// A page to load: the first one, or one that the page went to.
struct Load {
    url: String,
    html: String,
    cookie: String,
    storage: String,
}

/// How far the steps have come.
struct Run {
    app: bool,
    steps: Vec<Step>,
    done: usize,
    results: String,
    failed: u32,
    pages: u32,
}

enum Next {
    Go(Load),
    End(Left),
}

impl Run {
    fn say(&mut self, line: &str) {
        if self.results.len() + line.len() < MAX_HEAD {
            self.results.push_str(&line_of(line));
            self.results.push('\n');
        }
    }
}

/// `text` as HTML that shows it as it is.
fn as_html(text: &str) -> String {
    format!("<pre>{}</pre>", text.replace('&', "&amp;").replace('<', "&lt;"))
}

/// Asks Scry for the page that `nav` leads to. Gives nothing if the page stays.
fn go(ctx: &Ctx<'_>, nav: Array<'_>, run: &mut Run) -> rquickjs::Result<Option<Load>> {
    let (method, url, kind, body): (String, String, String, String) = (nav.get(0)?, nav.get(1)?, nav.get(2)?, nav.get(3)?);
    let save: Option<String> = nav.get(4)?;
    run.pages += 1;
    let body = bytes_of(&body);
    if run.pages > MAX_PAGES || !is_plain(&url) || !is_method(&method) || body.len() > MAX_BODY {
        run.say("the page was not gone to: too many pages, or an address that cannot be asked for");
        run.failed = run.done as u32;
        return Ok(None);
    }
    // Empty stands for none, and a file to save with no name of its own is "download".
    let save = save.map_or(String::new(), |name| if name.is_empty() { "download".to_string() } else { name.chars().filter(|c| !c.is_control()).take(70).collect() });
    let storage: String = ctx.globals().get::<_, Function>("__storage")?.call(())?;
    let storage = if storage.len() <= MAX_STORAGE { storage } else { String::new() };
    let line = format!("N {method} {url} {} {} {} {}", kind.len(), body.len(), save.len(), storage.len());
    if tell(&line, &[kind.as_bytes(), &body, save.as_bytes(), storage.as_bytes()]).is_err() {
        std::process::exit(3);
    }
    let got = answer();
    if got.status == 0 {
        run.say(&got.body);
        // Unless a file was saved, what follows was meant for the page that did not come: stop here.
        if got.binary {
            run.failed = run.done as u32;
        }
        return Ok(None);
    }
    if got.status >= 400 {
        let line = format!("{method} {url} \u{2192} {}", got.status);
        note(&line);
        trouble(&line);
    }
    let kind = got.kind.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let html = if kind.is_empty() || kind.contains("html") { got.body } else { as_html(&got.body) };
    // What the page before kept is of its own origin, and does not go along.
    Ok(Some(Load { url: got.url, html, cookie: got.cookie, storage: got.head }))
}

/// Lets the page settle after a step, and gives what `__tick` calls time up to.
fn settle(ctx: &Ctx<'_>, millis: f64, deadline: Instant) -> bool {
    let until = ctx.globals().get::<_, Function>("__until").and_then(|f| f.call::<_, f64>((millis,)));
    until.and_then(|until| drain(ctx, until, deadline)).unwrap_or_else(|e| {
        failed_script(&explain(ctx, e));
        false
    })
}

/// Whether the page is on its way to another.
fn is_going(ctx: &Ctx<'_>) -> rquickjs::Result<bool> {
    ctx.globals().get::<_, Function>("__goes")?.call::<_, String>(()).map(|url| !url.is_empty())
}

/// Takes the next step, and says what came of it. One that is for the page that this one is about to go to
/// is left for it.
fn take_step(ctx: &Ctx<'_>, run: &mut Run, deadline: Instant) -> rquickjs::Result<()> {
    let number = run.done + 1;
    let step = &run.steps[run.done];
    run.done = number;
    let (kind, target) = (step.kind.clone(), step.target.clone());
    let value = if kind == "upload" {
        step.value.iter().map(|&b| char::from(b)).collect()
    } else {
        String::from_utf8_lossy(&step.value).into_owned()
    };
    let (name, mime) = (step.name.clone(), step.mime.clone());
    TROUBLE.with_borrow_mut(Vec::clear);
    let globals = ctx.globals();
    let mut wrong = String::new();
    if kind == "wait" {
        let has: Function = globals.get("__has")?;
        if !has.call::<_, bool>((target.as_str(),))? {
            settle(ctx, 3.0 * STEP_MS, deadline);
            if is_going(ctx)? {
                run.done -= 1;
                return Ok(());
            }
            if !has.call::<_, bool>((target.as_str(),))? {
                wrong = "the page never said that".to_string();
            }
        }
    } else {
        let act: Function = globals.get("__step")?;
        let call = |act: &Function<'_>| act.call::<_, String>((kind.as_str(), target.as_str(), value.as_str(), name.as_str(), mime.as_str()));
        wrong = call(&act)?;
        // What it is about may still be on its way: "no field says …", "nothing to click says …".
        if wrong.starts_with("no") {
            settle(ctx, STEP_MS, deadline);
            if is_going(ctx)? {
                run.done -= 1;
                return Ok(());
            }
            wrong = call(&act)?;
        }
        jobs(ctx);
        settle(ctx, SETTLE_MS, deadline);
        // Why a form was not sent, if that was only known once the page had done its part.
        let late: String = globals.get::<_, Function>("__stepped")?.call(())?;
        if wrong.is_empty() {
            wrong = late;
        }
    }
    let mut line = format!("step {number}, {kind} {target}: {}", if wrong.is_empty() { "done" } else { &wrong });
    TROUBLE.with_borrow(|trouble| {
        if !trouble.is_empty() {
            line.push_str(&format!(" (but {})", trouble.join("; ")));
        }
    });
    run.say(&line);
    if !wrong.is_empty() {
        run.failed = number as u32;
    }
    Ok(())
}

/// Loads one page into a fresh context, runs its scripts, and takes what steps it can there.
fn load(ctx: &Ctx<'_>, page: &Load, run: &mut Run, started: Instant, deadline: Instant, stop: &Cell<Instant>, stopped: &Cell<bool>) -> rquickjs::Result<Next> {
    PAGE.with_borrow_mut(|url| url.clone_from(&page.url));
    let globals = ctx.globals();
    let host = Object::new(ctx.clone())?;
    host.set("fetch", Function::new(ctx.clone(), host_fetch)?)?;
    host.set("url", Function::new(ctx.clone(), host_url)?)?;
    host.set("soon", Function::new(ctx.clone(), |url: String| announce(&url))?)?;
    host.set("random", Function::new(ctx.clone(), host_random)?)?;
    host.set("now", Function::new(ctx.clone(), move || started.elapsed().as_secs_f64() * 1000.0)?)?;
    host.set("log", Function::new(ctx.clone(), |text: String| debug(&text))?)?;
    host.set("error", Function::new(ctx.clone(), |text: String| failed_script(&text))?)?;
    host.set("note", Function::new(ctx.clone(), |text: String| note(&text))?)?;
    host.set("cookie", Function::new(ctx.clone(), host_cookie)?)?;
    host.set("save", Function::new(ctx.clone(), host_save)?)?;
    globals.set("__host", host)?;
    ctx.eval::<(), _>(BUNDLE)?;
    let function = |name: &str| globals.get::<_, Function>(name);
    function("__load")?.call::<_, ()>((page.url.as_str(), page.html.as_str(), run.app, page.cookie.as_str(), page.storage.as_str()))?;
    // Taken before any script of the page runs, which could put others in their place.
    let (ready, before, after) = (function("__ready")?, function("__run")?, function("__ran")?);
    let (serialize, missed, goes) = (function("__serialize")?, function("__missed")?, function("__goes")?);
    let (nav, at, storage, snapshot) = (function("__nav")?, function("__at")?, function("__storage")?, function("__snapshot")?);
    let scripts: Vec<Array> = function("__scripts")?.call(())?;
    // Each of these is run, unless time runs out first.
    for script in &scripts {
        if script.get::<Option<String>>(2)?.is_none() {
            announce(&script.get::<String>(1)?);
        }
    }
    let mut whole = true;
    for (index, script) in scripts.iter().enumerate() {
        whole = Instant::now() <= deadline;
        if !whole {
            break;
        }
        let (module, address, text): (bool, String, Option<String>) = (script.get(0)?, script.get(1)?, script.get(2)?);
        before.call::<_, ()>((index,))?;
        let ok = run_script(ctx, module, &address, text);
        after.call::<_, ()>((index, ok))?;
        // Those that it wrote with document.write.
        while Instant::now() <= deadline && run_added(ctx)? {}
    }
    // Timers run on virtual time, up to this many milliseconds after the page began.
    for (state, limit) in [("DOMContentLoaded", 500.0), ("load", 10_000.0)] {
        whole = whole && ready.call::<_, ()>((state,)).and_then(|()| drain(ctx, limit, deadline)).unwrap_or_else(|e| {
            failed_script(&explain(ctx, e));
            false
        });
    }
    while run.app && !stopped.get() && Instant::now() <= deadline {
        if let Some(target) = nav.call::<_, Option<Array>>(())? {
            if let Some(next) = go(ctx, target, run)? {
                return Ok(Next::Go(next));
            }
            continue;
        }
        if run.done == run.steps.len() || run.failed > 0 {
            break;
        }
        take_step(ctx, run, deadline)?;
    }
    whole &= !stopped.get() && Instant::now() <= deadline;
    stop.set(Instant::now() + Duration::from_millis(2000));
    // As with time: scripts that used up their memory leave a page that still has to be written out.
    // SAFETY: the runtime of the context that this closure is lent.
    unsafe { rquickjs::qjs::JS_SetMemoryLimit(rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()), MEMORY + (256 << 20)) };
    let late = if whole { 0 } else { LATE };
    if run.failed == 0 && run.done < run.steps.len() {
        run.failed = run.done as u32 + 1;
        run.say(&format!("step {}: not taken, as time ran out", run.failed));
    }
    let keep = |text: String, most: usize| if text.len() <= most { text } else { String::new() };
    Ok(Next::End(Left {
        dom: serialize.call(())?,
        goes: goes.call(())?,
        at: keep(at.call(())?, MAX_URL),
        storage: if run.app { keep(storage.call(())?, MAX_STORAGE) } else { String::new() },
        // One that does not fit in memory is left out, and the page is not lost with it.
        snapshot: snapshot.call::<_, String>(()).map(|html| keep(html, MAX_DOM)).unwrap_or_default(),
        missed: missed.call::<_, u32>(())? & (LATE - 1) | late,
    }))
}

/// Loads the page in a fresh engine and returns what is left of it once it has gone quiet, after the
/// steps, which may have led to other pages.
fn render(first: Load, run: &mut Run, millis: u64) -> Result<Left, String> {
    let started = Instant::now();
    let deadline = started + Duration::from_millis(millis);
    // The engine itself stops a script here, one that never ends too. What it had made of the page by
    // then is still worth reading, so there is a little more time for that.
    let stop = Rc::new(Cell::new(deadline + Duration::from_millis(1500)));
    let stopped = Rc::new(Cell::new(false));
    let runtime = Runtime::new().map_err(|e| e.to_string())?;
    runtime.set_memory_limit(MEMORY as usize);
    runtime.set_max_stack_size(4 << 20);
    runtime.set_loader(Urls, Modules);
    runtime.set_interrupt_handler(Some(Box::new({
        let (stop, stopped) = (stop.clone(), stopped.clone());
        move || {
            let late = Instant::now() > stop.get();
            stopped.set(stopped.get() || late);
            late
        }
    })));
    runtime.set_host_promise_rejection_tracker(Some(Box::new(|_, _, reason, handled| {
        if handled {
            // It was told of this one before.
            ERRORS.set(ERRORS.get().saturating_sub(1));
        } else {
            failed_script(&format!("unhandled rejection: {}", describe(reason)));
        }
    })));
    let mut page = first;
    loop {
        let context = Context::full(&runtime).map_err(|e| e.to_string())?;
        let next = context.with(|ctx| load(&ctx, &page, run, started, deadline, &stop, &stopped).map_err(|e| explain(&ctx, e)))?;
        match next {
            Next::Go(next) => page = next,
            Next::End(left) => return Ok(left),
        }
    }
}

/// The page, and what is to be done with it, as Scry sent them.
fn read_job(input: &mut impl BufRead, parent: Option<usize>) -> io::Result<(Load, Run, u64)> {
    let line = read_line(input)?;
    let words: Vec<&str> = line.split(' ').collect();
    let ["JOB", from, url, html, millis, app, cookie, storage, steps] = words[..] else { return Err(bad("not a job")) };
    let [from, url, html, millis, app, cookie, storage, steps] = numbers([from, url, html, millis, app, cookie, storage, steps])?;
    if parent.is_some_and(|parent| parent != from) {
        return Err(bad("the parent ended before this was tied to it"));
    }
    let page = Load {
        url: read_block(input, url, MAX_URL)?,
        html: read_block(input, html, MAX_BODY)?,
        cookie: read_block(input, cookie, MAX_HEAD)?,
        storage: read_block(input, storage, MAX_STORAGE)?,
    };
    let mut run = Run { app: app == 1, steps: Vec::new(), done: 0, results: String::new(), failed: 0, pages: 0 };
    for _ in 0..steps.min(100) {
        let line = read_line(input)?;
        let words: Vec<&str> = line.split(' ').collect();
        let ["P", kind, target, value, name, mime] = words[..] else { return Err(bad("not a step")) };
        let [kind, target, value, name, mime] = numbers([kind, target, value, name, mime])?;
        run.steps.push(Step {
            kind: read_block(input, kind, 20)?,
            target: read_block(input, target, MAX_HEAD)?,
            value: read_bytes(input, value, MAX_BODY)?,
            name: read_block(input, name, 300)?,
            mime: read_block(input, mime, 200)?,
        });
    }
    Ok((page, run, millis as u64))
}

/// The worker's whole life: jail itself, take one page from its input, run its scripts, and write what
/// they made of it. To `test` the jail it tries to get out instead.
pub fn worker(test: bool) -> ! {
    // On Windows the jail is there from the start, so a test of it has to be started inside one.
    #[cfg(windows)]
    if test && !os::is_contained() {
        os::relay();
    }
    let (free, parent) = os::prepare();
    let run = move || -> io::Result<()> {
        // Nothing of the page has been read yet. Everything past this line is what a server chose.
        if free.and_then(|()| os::jail()).is_err() {
            os::no_jail();
        }
        if test {
            os::probe();
            return Ok(());
        }
        let (page, mut run, millis) = read_job(&mut io::stdin().lock(), parent)?;
        let left = render(page, &mut run, millis).map_err(|e| {
            debug(&e);
            bad("the engine failed")
        })?;
        let goes = if left.goes.len() > MAX_URL { "" } else { &left.goes };
        let log = LOG.with_borrow(|lines| lines.iter().map(|line| format!("{line}\n")).collect::<String>());
        let line = format!(
            "D {} {} {} {} {} {} {} {} {} {}",
            ERRORS.get(), left.missed, run.failed, goes.len(), left.dom.len(), left.at.len(), left.storage.len(),
            log.len(), run.results.len(), left.snapshot.len(),
        );
        tell(&line, &[goes.as_bytes(), left.dom.as_bytes(), left.at.as_bytes(), left.storage.as_bytes(), log.as_bytes(), run.results.as_bytes(), left.snapshot.as_bytes()])
    };
    // A thread of its own, for a stack that deep script needs, whatever called this.
    let done = std::thread::Builder::new().stack_size(16 << 20).spawn(run).ok().and_then(|t| t.join().ok());
    std::process::exit(if matches!(done, Some(Ok(()))) { 0 } else { 1 })
}
