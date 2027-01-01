//! What lasts beyond one request: cookies, what pages keep in their storage, the session file that
//! carries both to the next run, and the files that a page hands out.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_COOKIES: usize = 200;
const MAX_COOKIE: usize = 4096;
const MAX_ORIGINS: usize = 20;
const MAX_SESSION: u64 = 8 << 20;
/// What the pages of all origins keep together, which with the cookies fits in a session file.
const MAX_KEPT: usize = 6 << 20;
const FIRST_LINE: &str = "scry-session 1";

struct Cookie {
    name: String,
    value: String,
    domain: String,
    /// Only for the very host that set it.
    host_only: bool,
    path: String,
    secure: bool,
    http_only: bool,
    /// Seconds since 1970, or 0 for one that says no end.
    expires: u64,
}

/// Where a request goes, as cookies see it: the host without its port, and the path without a query.
pub struct Place<'a> {
    pub https: bool,
    pub host: &'a str,
    pub path: &'a str,
}

#[derive(Default)]
pub struct Jar {
    cookies: Vec<Cookie>,
    /// What the pages of each origin keep, as JSON.
    storage: Vec<(String, String)>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// The time that an Expires attribute names, such as "Wed, 09 Jun 2021 10:18:14 GMT", in seconds since 1970.
fn date(text: &str) -> Option<u64> {
    let (mut day, mut month, mut year, mut clock) = (None, None, None, None);
    for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == ':')) {
        let names = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
        let start = word.get(..3).map(str::to_ascii_lowercase);
        if word.contains(':') {
            let mut parts = word.split(':').map(|part| part.parse::<u64>().ok().filter(|&n| n < 61));
            clock = Some((parts.next()??, parts.next()??, parts.next()??));
        } else if let Ok(number) = word.parse::<u64>() {
            if day.is_none() && word.len() <= 2 {
                day = Some(number);
            } else {
                // Two digits of a year are of this century, up to 69.
                year = Some(if number < 70 { number + 2000 } else if number < 100 { number + 1900 } else { number });
            }
        } else if let Some(found) = names.iter().position(|name| Some(*name) == start.as_deref()) {
            month = Some(found as u64 + 1);
        }
    }
    let (day, month, year, (hour, minute, second)) = (day?, month?, year?, clock?);
    if !(1601..=9999).contains(&year) || !(1..=31).contains(&day) {
        return None;
    }
    // Days since 1970, counted in years that start in March, so that the leap day is the last.
    let years = if month > 2 { year } else { year - 1 };
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = (years * 365 + years / 4 - years / 100 + years / 400 + of_year).saturating_sub(719_468);
    Some(days * 86400 + hour * 3600 + minute * 60 + second)
}

/// Whether `host` is `domain` or a name under it. Names under an IP address there are not.
fn under(host: &str, domain: &str) -> bool {
    host.eq_ignore_ascii_case(domain)
        || (host.len() > domain.len()
            && host.is_char_boundary(host.len() - domain.len())
            && host[host.len() - domain.len()..].eq_ignore_ascii_case(domain)
            && host[..host.len() - domain.len()].ends_with('.')
            && !host.ends_with(|c: char| c.is_ascii_digit()))
}

/// Whether what is sent there cannot be read on the way: https, or this very machine.
fn is_safe(place: &Place) -> bool {
    place.https || ["localhost", "127.0.0.1", "::1"].iter().any(|name| place.host.eq_ignore_ascii_case(name))
}

fn on_path(path: &str, cookie: &str) -> bool {
    path.starts_with(cookie) && (path.len() == cookie.len() || cookie.ends_with('/') || path[cookie.len()..].starts_with('/'))
}

/// What may stand in a header and in a line of the session file.
fn is_clean(text: &str) -> bool {
    !text.contains(|c: char| c.is_control())
}

impl Jar {
    /// A Set-Cookie line, from a server or, with `by_script`, from a script's document.cookie.
    pub fn take(&mut self, line: &str, place: &Place, by_script: bool) {
        if line.len() > MAX_COOKIE || !is_clean(line) {
            return;
        }
        let mut parts = line.split(';');
        let Some((name, value)) = parts.next().and_then(|pair| pair.split_once('=')) else {
            return;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() {
            return;
        }
        let folder = place.path.rfind('/').map_or("/", |at| if at == 0 { "/" } else { &place.path[..at] });
        let mut cookie = Cookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: place.host.to_ascii_lowercase(),
            host_only: true,
            path: folder.to_string(),
            secure: false,
            http_only: false,
            expires: 0,
        };
        let mut age = None;
        for part in parts {
            let (key, given) = part.split_once('=').unwrap_or((part, ""));
            let (key, given) = (key.trim().to_ascii_lowercase(), given.trim());
            if key == "secure" {
                cookie.secure = true;
            } else if key == "httponly" {
                cookie.http_only = !by_script;
            } else if key == "path" && given.starts_with('/') {
                cookie.path = given.to_string();
            } else if key == "max-age" {
                age = given.parse::<i64>().ok();
            } else if key == "expires" {
                cookie.expires = date(given).map_or(0, |at| at.max(1));
            } else if key == "domain" && !given.is_empty() {
                let domain = given.trim_start_matches('.').to_ascii_lowercase();
                // ponytail: no list of public suffixes, so "co.uk" passes. The jar is one user's, for the
                // sites that this one was pointed at.
                if !under(place.host, &domain) || (!domain.contains('.') && !place.host.eq_ignore_ascii_case(&domain)) {
                    return;
                }
                cookie.host_only = false;
                cookie.domain = domain;
            }
        }
        if let Some(age) = age {
            cookie.expires = if age <= 0 { 1 } else { now().saturating_add(age as u64) };
        }
        // As in browsers: plain http neither sets nor replaces a Secure cookie, and these two names are
        // promises about how one was set.
        if !is_safe(place) && (cookie.secure || self.cookies.iter().any(|old| old.secure && old.name == cookie.name && old.domain == cookie.domain)) {
            return;
        }
        if name.starts_with("__Secure-") && !cookie.secure {
            return;
        }
        if name.starts_with("__Host-") && !(cookie.secure && cookie.host_only && cookie.path == "/") {
            return;
        }
        let same = |old: &Cookie| old.name == cookie.name && old.domain == cookie.domain && old.path == cookie.path;
        // A script cannot change what is kept from scripts.
        if by_script && self.cookies.iter().any(|old| same(old) && old.http_only) {
            return;
        }
        self.cookies.retain(|old| !same(old));
        if cookie.expires != 0 && cookie.expires <= now() {
            return;
        }
        if self.cookies.len() >= MAX_COOKIES {
            self.cookies.remove(0);
        }
        self.cookies.push(cookie);
    }

    /// The cookies for a request, as its Cookie header says them, or those that a script may read there.
    pub fn cookies(&self, place: &Place, for_script: bool) -> String {
        let time = now();
        let mut out = String::new();
        for cookie in &self.cookies {
            let host = if cookie.host_only { place.host.eq_ignore_ascii_case(&cookie.domain) } else { under(place.host, &cookie.domain) };
            if !host || !on_path(place.path, &cookie.path) || (cookie.secure && !is_safe(place)) {
                continue;
            }
            if (for_script && cookie.http_only) || (cookie.expires != 0 && cookie.expires <= time) {
                continue;
            }
            if !out.is_empty() {
                out.push_str("; ");
            }
            out.push_str(&format!("{}={}", cookie.name, cookie.value));
        }
        out
    }

    pub fn storage(&self, origin: &str) -> &str {
        self.storage.iter().find(|(at, _)| at == origin).map_or("", |(_, json)| json.as_str())
    }

    pub fn keep(&mut self, origin: &str, json: &str) {
        if !is_clean(json) || json.is_empty() || json.len() > MAX_KEPT {
            return;
        }
        self.storage.retain(|(at, _)| at != origin);
        while self.storage.len() >= MAX_ORIGINS || self.storage.iter().map(|(_, kept)| kept.len()).sum::<usize>() + json.len() > MAX_KEPT {
            self.storage.remove(0);
        }
        self.storage.push((origin.to_string(), json.to_string()));
    }

    /// Reads the session file. One that is not there yet is an empty session.
    pub fn load(file: &str) -> Result<Jar, String> {
        let mut text = String::new();
        match File::open(file) {
            Ok(open) => {
                open.take(MAX_SESSION).read_to_string(&mut text).map_err(|e| format!("cannot read the session file: {e}"))?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Jar::default()),
            Err(e) => return Err(format!("cannot read the session file: {e}")),
        }
        let mut lines = text.lines();
        // Writing would destroy a file that was named by mistake.
        if !text.is_empty() && lines.next() != Some(FIRST_LINE) {
            return Err("the session file is not one that scry wrote".to_string());
        }
        let mut jar = Jar::default();
        for line in lines {
            let field: Vec<&str> = line.split('\t').collect();
            if field.len() == 9 && field[0] == "C" {
                jar.cookies.push(Cookie {
                    domain: field[1].to_string(),
                    host_only: field[2] == "1",
                    path: field[3].to_string(),
                    secure: field[4] == "1",
                    http_only: field[5] == "1",
                    expires: field[6].parse().unwrap_or(1),
                    name: field[7].to_string(),
                    value: field[8].to_string(),
                });
            } else if field.len() == 3 && field[0] == "S" {
                jar.storage.push((field[1].to_string(), field[2].to_string()));
            }
        }
        Ok(jar)
    }

    /// Writes the session file, which holds what signs its user in, so that only they can read it.
    pub fn save(&self, file: &str) -> Result<(), String> {
        let mut text = format!("{FIRST_LINE}\n");
        for c in &self.cookies {
            let flag = |on: bool| u8::from(on);
            text.push_str(&format!(
                "C\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                c.domain, flag(c.host_only), c.path, flag(c.secure), flag(c.http_only), c.expires, c.name, c.value
            ));
        }
        for (origin, json) in &self.storage {
            text.push_str(&format!("S\t{origin}\t{json}\n"));
        }
        // Written beside it and moved over it, so that it is always whole, and readable by its user alone
        // also where a file of that name was open to others.
        let new = format!("{file}.new-{}", std::process::id());
        let mut how = OpenOptions::new();
        how.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
        let written = how.open(&new).and_then(|mut open| open.write_all(text.as_bytes())).and_then(|()| std::fs::rename(&new, file));
        written.map_err(|e| {
            let _ = std::fs::remove_file(&new);
            format!("cannot write the session file: {e}")
        })
    }
}

/// A file name that a server or a page chose, made one that only names a file in the folder for downloads.
/// Each starts with "scry-", so that none passes for a file that programs and agents read on their own,
/// such as CLAUDE.md or package.json, or for a Windows device.
pub fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let kept: String = last.chars().filter(|&c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | ' ' | '(' | ')')).collect();
    let kept = kept.trim_matches([' ', '.']);
    // The end says what kind of file it is, so that is what stays of a long name.
    let long = kept.chars().count().saturating_sub(70);
    let kept: String = kept.chars().skip(long).collect();
    match kept.trim_matches([' ', '.']) {
        "" => "scry-download".to_string(),
        name => format!("scry-{name}"),
    }
}

/// Writes a file that a page handed out into `folder`, and never over one that is there. Gives its path.
pub fn save_download(folder: &str, name: &str, data: &[u8]) -> Result<String, String> {
    let name = safe_name(name);
    let (stem, end) = match name.rfind('.') {
        Some(at) if at > 0 => name.split_at(at),
        _ => (name.as_str(), ""),
    };
    std::fs::create_dir_all(folder).map_err(|e| format!("cannot make the folder for downloads: {e}"))?;
    for number in 0..100u32 {
        let numbered = if number == 0 { name.clone() } else { format!("{stem}-{number}{end}") };
        let path = std::path::Path::new(folder).join(numbered);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(data).map_err(|e| format!("cannot write a download: {e}"))?;
                // Marked as from the internet, as browsers mark it, so that Windows asks before it runs one.
                #[cfg(windows)]
                {
                    let mut mark = path.clone().into_os_string();
                    mark.push(":Zone.Identifier");
                    let _ = std::fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n");
                }
                return Ok(path.display().to_string());
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("cannot write a download: {e}")),
        }
    }
    Err("too many downloads of one name are there".to_string())
}

/// The name that a Content-Disposition header gives a file, or nothing.
pub fn file_name(disposition: &str) -> String {
    let mut plain = String::new();
    for part in disposition.split(';').skip(1) {
        let Some((key, value)) = part.split_once('=') else { continue };
        let (key, value) = (key.trim().to_ascii_lowercase(), value.trim().trim_matches('"'));
        if key == "filename*" {
            // As in "UTF-8''na%C3%AFve.pdf".
            let encoded = value.rsplit('\'').next().unwrap_or("").as_bytes();
            let mut bytes = Vec::new();
            let mut at = 0;
            while at < encoded.len() {
                let hex = encoded.get(at + 1..at + 3).and_then(|two| std::str::from_utf8(two).ok()).and_then(|two| u8::from_str_radix(two, 16).ok());
                match hex {
                    Some(byte) if encoded[at] == b'%' => {
                        bytes.push(byte);
                        at += 3;
                    }
                    _ => {
                        bytes.push(encoded[at]);
                        at += 1;
                    }
                }
            }
            return String::from_utf8_lossy(&bytes).into_owned();
        }
        if key == "filename" {
            plain = value.to_string();
        }
    }
    plain
}
