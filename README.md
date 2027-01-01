<img src="docs/img/hero.svg" alt="Scry: see the web without a screen. A headless browser for AI agents." width="100%">

<p align="center">
  <img src="https://img.shields.io/badge/version-0.3.3-3fb950" alt="Version 0.3.3">
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-Apache_2.0-58a6ff" alt="Licence: Apache 2.0"></a>
  <img src="https://img.shields.io/badge/written_in-Rattle-a371f7" alt="Written in Rattle">
  <img src="https://img.shields.io/badge/Claude_Code-plugin-d97757" alt="Claude Code plugin">
  <img src="https://img.shields.io/badge/JavaScript-with_----js-8b949e" alt="JavaScript runs with --js, on Linux and Windows">
</p>

**Scry** is a headless browser for AI agents. Give it a URL and it prints the page as compact text with numbered links. It starts no JavaScript engine unless you ask for one with `--js`; the goal is to load pages faster and use less memory than [Obscura](https://github.com/h4ckf0r0day/obscura) on pages that need none.

> [!IMPORTANT]
> **Version 0.3.3** reads one page per call, on x86_64 Linux and Windows. With `--js` it runs a page's JavaScript, on Linux and WSL 2 only. It cannot click, fill forms or log in. The source here can, and runs scripts on native Windows too ([using an app](#using-an-app-steps-a-session-files)); that is not in a release yet.

## 🚀 Getting started with Claude Code

In a Claude Code session:

```text
/plugin marketplace add cdmx-in/scry
/plugin install scry@scry
```

Or from a terminal, which does the same:

```sh
claude plugin marketplace add cdmx-in/scry
claude plugin install scry@scry
```

Already have it? `claude plugin marketplace update scry`, then `claude plugin update scry@scry`.

Start a new session, then ask for a page in plain words:

```text
Use scry to read https://docs.python.org/3/library/functools.html and tell me what functools.cache does
```

Claude runs `scry`, follows links if it has to, and answers; Claude Code may ask your permission first. `/scry:browse` loads the plugin's instructions by hand.

There is nothing to build: on first use the plugin downloads a release binary and checks it against a pinned checksum. It needs x86_64 Linux with AVX2 and glibc 2.34 or newer, or x86_64 Windows. There are no binaries for other systems yet.

**On Windows** the same commands work in two places: in Claude Code on Windows itself, which needs [Git for Windows](https://git-scm.com/downloads/win) for it and gets a native program, and inside [WSL 2](https://learn.microsoft.com/windows/wsl/install), with Ubuntu 22.04 or newer, which gets the Linux program. Only the Linux program has a proof check: see [On Windows](#-on-windows).

This is what `scry --links http://info.cern.ch/` hands to Claude:

```text
200 http://info.cern.ch/
--- page text, untrusted · a9106ddf811714d5
http://info.cern.ch
http://info.cern.ch - home of the first website
From here you can:
Browse the first website{#1}
Browse the first website using the line-mode browser simulator{#2}
Learn about the birth of the web{#3}
Learn about CERN, the physics laboratory where the web was born{#4}
{#1} http://info.cern.ch/hypertext/WWW/TheProject.html
{#2} http://line-mode.cern.ch/www/hypertext/WWW/TheProject.html
{#3} http://home.web.cern.ch/topics/birth-web
{#4} http://home.web.cern.ch/about
--- end a9106ddf811714d5
```

## 🛠️ On the command line

Take the binary from the [latest release](https://github.com/cdmx-in/scry/releases/latest), or build it yourself:

```sh
# 1. Clone
git clone https://github.com/cdmx-in/scry && cd scry
# 2. Give it a Rattle compiler: ./setup.sh alone downloads one if a release here has it, and
#    says how to build it if not (that takes hours). Have one already? ./setup.sh /path/to/rattle
./setup.sh
# 3. Proof check, then compile
bazel build //:scry
# 4. Read a page
bazel-bin/scry https://example.com/
```

**You need** x86_64 Linux with AVX2, 16 GiB of memory, `gcc` and [Bazelisk](https://github.com/bazelbuild/bazelisk) installed as `bazel`. The [Rattle](https://github.com/anthropics/rattle) project has no compiler download. `./setup.sh` fetches one that was built for Scry when [`rattle.sha256`](rattle.sha256) names it, and checks it against the hash there; whoever has built one attaches it with `./publish-rattle.sh`. With a downloaded compiler you trust whoever built it for what the proof check says; to check that on your own, build the compiler yourself. Building it takes 4 to 6 hours and needs 32 GiB of memory, [rustup](https://rustup.rs), Bash 4.4+ and coreutils 8.31+. On a network that inspects HTTPS, Bazel's own Java does not trust the inspector, and the build stops at `PKIX path building failed`. Point it at a Java trust store that does; on Debian and Ubuntu: `bazel --host_jvm_args=-Djavax.net.ssl.trustStore=/etc/ssl/certs/java/cacerts --host_jvm_args=-Djavax.net.ssl.trustStorePassword=changeit build //:scry`. Tests: `tests/test.sh bazel-bin/scry` (needs `python3` and `openssl`; some checks need root).

Usage (flags go before the URL; nothing may follow it):

```text
scry [--js] [--do STEP]... [--session FILE] [--allow ORIGIN]... [--allow-private] [--insecure] [--links] [--log] [--meta]
     [--from N] [--max N] [--find TEXT] [--fail] [--expect TEXT] [--download DIR] [--save FILE] [--ca-file PEM] http[s]://host[:port]/path
```

`--js` runs the page's scripts first ([below](#pages-written-by-javascript)), `--do`, `--session`, `--allow`, `--insecure`, `--log`, `--download` and `--save` are for [using an app](#using-an-app-steps-a-session-files), `--links` lists the URLs behind the link numbers shown, `--from N` reads on from N characters into the page, `--max N` prints up to N characters in one call (100 to 20,000; 4,000 by default) as long as they fit in 21,000 bytes, `--find TEXT` jumps to where the page says TEXT, `--meta` shows what the page says about itself in place of its text, `--fail` and `--expect TEXT` set the exit status ([below](#in-test-scripts)), `--ca-file PEM` also trusts a private certificate authority (without the flag, the environment variable `SCRY_CA_FILE` can name the file), and `--allow-private` permits private, local and neighbouring addresses. A URL that ends in `#name` starts at that part of the page. A link is marked `{#1}` in the text, and a table cell with no text prints as `(blank)` when text follows it in its row.

**On a long page the first call leaves the menus out**, so that it starts with the article: every `<nav>`, a list of more than ten links in a `<header>`, and what comes before `<main>`, but for the title. The first line says so, for example `· 6210 characters of menus and page header left out; --from 0 shows them`. That holds only for a page that does not fit in one call and has other text to show, and only without `--from`, `--find` and `#name`. `--find` looks in the menus too.

**Form fields** are shown, to read only: `[email, required]`, `[checkbox, checked]`, `[text: what it holds]`, `[text, placeholder: Your name]`, `[select: Red | *Blue*]`, where the stars mark what is selected. If nothing is marked, a browser shows the first. The value of a password field is never printed, nor that of a field for a one-time code or a payment card if the page names it as such. A hidden field is left out.

**Elements that touch**, such as `<span>Head Baker</span><span>Kitchen</span>`, get a space between them only where no word can go on: beside a button or a label, between a number and a word, and before a capital if one of the pieces has several words. So `<span>Java</span><span>Script</span>` stays one word, and so does `<span>Light</span><span>Dark</span>`.

### In test scripts

By itself Scry exits with 0 for any page that it could read, also for a 404. Two flags change that. They still print the page, and say on standard error what is wrong:

- `--fail` exits with 1 if the status is not 2xx or 3xx.
- `--expect TEXT` exits with 1 if TEXT is nowhere on the page. The whole page is searched, not only the part that is printed, and the case of the letters A to Z does not count.

```sh
scry --fail --expect 'Order received' 'https://shop.example/thanks'
scry --meta --expect '"price": "9.50"' 'https://shop.example/plums'   # in the structured data
```

`--meta` prints the title, description, canonical URL and JSON-LD, inside the fence and in parts like any text. One that the page lacks is `(none)`, and one that it has twice is there twice. With `--js` it shows them as the scripts left them.

### Pages written by JavaScript

`--js` runs a page's scripts and prints what they made of it.

```text
$ scry --js https://quotes.toscrape.com/js/
200 https://quotes.toscrape.com/js/ · js: run, 1 request
--- page text, untrusted · 9e48d32fa280c53a
Quotes to Scrape
…
```

**The first line says what became of the scripts, and what may be missing**, for example `js: run, but parts of the page may be missing: 2 requests not sent, as scry sends only GET; 1 script error`. If they fail altogether, or leave the page with hardly any text, you get the page without them, and that is said too. It cannot notice everything: a page that finds out for itself that something is lacking, and shows less, looks complete.

- **Only GET is sent** by `--js` alone. A page that asks for its data with POST, as many searches and most GraphQL apps do, stays incomplete, and headers that scripts set, such as a login token, are left out. With `--do` or `--session` [both are sent](#using-an-app-steps-a-session-files).
- **No layout and no CSS.** What a style sheet hides is printed. Drawings, frames, background workers and live connections are left out, and nothing is scrolled.
- **With an app of your own,** `--js --allow-private http://localhost:3000/` lets the page reach that very scheme, host and port, and no other private address. An app whose API is on another port does not work.
- **Dates and numbers** that a script formats come out in American English and UTC.
- **Limits:** 20 seconds for all scripts, 300 requests, 32 MiB of replies, 512 MiB of memory. Timers do not have to be waited for, up to 10 seconds of them.

What this means for safety is [below](#%EF%B8%8F-safety).

### Using an app: steps, a session, files

`--do STEP` acts on the page, one step per flag, in order. `--session FILE` keeps cookies and what the page stores, so the next call is still signed in. Both run the page's scripts and let the app work: it may send POST and other requests, headers of its own and cookies.

```sh
export SCRY_PASSWORD='...'   # so that it is not on the command line
scry --allow-private --session ~/orders.session \
  --do 'fill Email=dana@example.com' --do 'fill Password=env:SCRY_PASSWORD' --do 'click Sign in' \
  --do 'fill Code=123456' --do 'click Verify' http://localhost:3000/login
scry --allow-private --session ~/orders.session --do 'fill Status=Late' --do 'click A-1002 >> Approve' http://localhost:3000/orders
```

| Step | What it does |
|---|---|
| `click TEXT` | Clicks the button, link, box or anything else that says TEXT |
| `fill FIELD=VALUE` | Types into a field or rich text, or picks from a list. A code goes into its one-digit boxes |
| `press KEY` | Presses `Enter`, `Escape` or another key where the last step was |
| `upload FIELD=PATH` | Chooses a file, up to 16 MiB |
| `open URL` | Goes to another page, as a link would |
| `wait TEXT` | Waits until the page says TEXT |

A FIELD or TEXT is what a person sees (label, button text, placeholder), its `name` or `id`, or a CSS selector. `Delete[2]` is the second one, and `INV-7 >> Delete` is the one in the row or card that says INV-7. If that one has none, the step fails: it never takes another record's. A `VALUE` of `env:SCRY_NAME` is read from that variable. Each step is reported as done or not, with what failed behind it, such as `(but POST /api/save → 500)`. After one that could not be done, or that led to a page that was refused, no other is taken, and Scry exits with 1.

- `--log` adds the requests and the console: what a developer would look for in a browser's tools.
- `--download DIR` saves the files that the app hands out, as `scry-<name>`. It never writes over one.
- `--save FILE` writes the page as it is at the end, as HTML to open in a browser and look at. It is a copy, not a window: nothing in it runs, and passwords are not in it.
- `--insecure` takes a certificate that does not hold, such as an expired one on a portal of your own. Only at a private address, and the first line says `certificate not checked`. Whoever can take over that address then gets what is sent, the session's cookies too.

**The app is only where you point it.** Anything but a plain GET, and cookies, go only from and to the origin that you typed, and those of `--allow` (one flag each: `--allow https://login.example.com`). A page of any other origin is not gone to, and a redirect from the typed address to another site gets no step. `--allow` opens a private address only when the typed page is on one itself. A `confirm()` that a step leads to is accepted; one that a page asks by itself is not. A form that would put a password in the address is not sent. Hidden files, Linux's `/proc`, `/sys` and `/dev`, and Scry's own session files are not uploaded.

**Not there:** no layout or CSS, so nothing is dragged, hovered by position or drawn on; no frames, workers or WebSockets; no passkeys or CAPTCHAs; a PDF is saved, not rendered. Of `crypto.subtle` there is only SHA-256, and back and forward work within one page only. There is no `ReadableStream`, so a Next.js App Router page shows what the server sent, and its scripts do not bring it to life. One call takes up to 90 seconds and 12 pages.

## 🪟 On Windows

| Where Scry runs | Proof check |
|---|---|
| Linux x86_64 | Passed, on the conditions under [Safety](#%EF%B8%8F-safety) |
| WSL 2 | The same program, on the same conditions |
| WSL 1 | No claim: it is not a Linux kernel |
| Native Windows | **None.** |

**The native Windows program is not proof-checked.** Rattle only makes programs for Linux. `rustc` compiles this one from the same source files, so it has Rust's own checks and not Rattle's proof. It passes the same tests, on Windows Server 2025, and prints the same bytes. It has also been tried on a Windows 11 PC.

**`--js` on Windows** has a jail of its own: the engine runs as an [AppContainer](js/src/windows.rs) with no capabilities, which has no network and none of your files, in a job that lets it start no process, and it gives up runnable memory, unsigned libraries and the window system before it reads the page. It is not the Linux jail: Windows' own files and some of its registry stay readable, and the network block is Windows' firewall's work.

**In PowerShell**, start it with the plugin's `bin/scry.ps1`, not directly: Windows PowerShell 5.1 garbles letters such as `é` and `あ` when it captures what the program itself prints. In cmd and Git Bash the program can be run as it is.

It is not signed, so Smart App Control may block it. To build it yourself you need [rustup](https://rustup.rs) and Microsoft's C++ build tools:

```sh
cargo build --release
target/release/scry https://example.com/
```

The plugin runs your build, in Git Bash and in PowerShell, if the environment variable `SCRY_BINARY` names it. Tests, in Git Bash: `tests/test.sh target/release/scry.exe` and `tests/plugin.sh target/release/scry.exe`.

## 🧭 Status

| ✅ Works today | 🔜 Not yet |
|---|---|
| HTTP and HTTPS ([rustls](https://github.com/rustls/rustls), Mozilla's root certificates built in, and those that the system trusts) | A proof-checked Windows program |
| JavaScript with `--js`, on Linux and Windows | Layout and CSS |
| Clicking, forms, uploads and downloads with `--do` | A window to watch |
| Cookies and sign-ins with `--session` | Frames, workers, WebSockets |
| Redirects and chunked replies | Passkeys |
| Readable text with numbered links, and form fields to read | Compressed replies |
| Long pages in parts, from a number, a `#name` or a phrase | Character sets other than UTF-8 |
| Page text fenced as untrusted, with a random mark | A real HTML parser without `--js` |
| Private and local addresses refused | Post-quantum key exchange, an MCP server |
| Size and time limits | |
| Text, source code, JSON and XML shown as sent | |

## 📊 Compared with Obscura

Method and results: [bench/README.md](bench/README.md).

| | Scry 0.2 | Obscura 0.2.9 |
|---|---|---|
| Peak memory | **1.8 to 5.2 MiB** | 28 to 62 MiB |
| Program size | **3.2 MB** | 60.8 MB |
| Local static page, one call | **3.3 to 12.1 ms** | 13 to 35 ms |
| Python docs page | **71 ms** | 1,198 ms |
| Wikipedia article | **539 ms** | 1,529 ms |
| rust-lang.org | **95 ms** | 214 ms |
| Hacker News | 1,047 ms | 1,285 ms |
| example.com | **56 ms** | 91 ms |
| Page written by JavaScript | cannot read it | **reads it** |
| Whole 879 KB page | 35 calls, 0.4 s | **1 call, 35 ms** |

One Scry call is shorter only because it stops at 4,000 characters unless asked for more: its text is not tighter than Obscura's. One machine, five runs per real page, so read the small differences as noise. All this was measured without `--js`, which is newer: it makes the Linux program 5.8 MB, and with it a small page takes about 40 ms and 15 MiB.

### With `--js`, and against agent-browser

Public pages, median time to print the page's text. agent-browser is shown with a new browser / one that was already running.

| Page | Scry 0.3.2 | Scry `--js` | Obscura 0.2.9 | agent-browser 0.27.0 |
|---|---|---|---|---|
| example.com | **86 ms** | 234 ms | 201 ms | 1,888 / 318 ms |
| Python docs, `json` | **124 ms** | 1,554 ms | 867 ms | 2,807 / 792 ms |
| Wikipedia, "Web browser" | **512 ms** | 5,786 ms | 1,847 ms | 4,006 / 587 ms |
| Hacker News | 1,286 ms | 2,514 ms | 1,771 ms | 3,395 / **608 ms** |
| quotes.toscrape.com/js | cannot read it | 2,792 ms | 2,662 ms | 5,455 / **1,270 ms** |
| react.dev/learn | **177 ms** | 11,960 ms | 3,944 ms | 2,938 / 726 ms |
| A GitHub repository | 1,218 ms | 19,833 ms | 4,233 ms | 3,365 / **912 ms** |
| MDN, Fetch API | 502 ms | 2,861 ms | 2,962 ms | 1,982 / **395 ms** |
| npm package page | **138 ms** | 2,853 ms | text left out the content | met a bot check |
| Memory, these pages | **4 to 6 MiB** | 11 to 46 MiB | 29 to 136 MiB | 309 to 432 MiB |

- Without `--js`, Scry was faster than Obscura, which runs the scripts, on every page that it could read. A warm agent-browser was faster on three.
- With `--js`, Obscura was faster on every page but MDN, about 3 to 5 times on Wikipedia, react.dev and GitHub.
- The Scry that was measured could not click, fill in forms, log in or keep cookies. The other two could. It [can now](#using-an-app-steps-a-session-files); these times were not measured again.

Measured on 2026-12-30: Obscura with `fetch --dump text`, agent-browser with Chrome 159 and `open` then `get text body`. x86_64 Linux with 12 CPUs, not reserved for this, on a network that inspects HTTPS; 3 runs a page. Scry and Obscura ran in one container, a new process a call, timed by the wall clock, with peak memory from GNU `time`. agent-browser ran on the host, so compare its times only roughly; its memory is the proportional set size of its whole process tree after the load. A Scry call prints the first 4,000 characters, the others the whole page. The script that made these figures is not in this repository.

## 🛡️ Safety

- **Proof check, with a condition, on Linux and WSL 2 only.** The [native Windows program](#-on-windows) has none. The Rattle build passes its memory-safety proof check, but the verdict is conditional: it takes on trust the TLS crate (rustls with ring), the script engine crate, and the calls into both. The second is [`js/`](js/src/lib.rs): QuickJS-ng, which is written in C, its Rust bindings, the `url` crate, and also the code that jails the engine. It does not show that Scry does the right thing, or that it never stops with a panic.
- **Private addresses are refused:** private, loopback, link-local, this machine's own and, however public they look, its neighbours', such as a container or another machine on your network. Scry connects to the very address it checked, and a public server cannot redirect you inside, even with `--allow-private`.
- **How it knows a neighbour, on Linux:** by the kernel's routes. A neighbour is any address in a network that this machine is attached to with no gateway in between, any that shares the first 64 bits of its IPv6 address, and any that a VPN for only some networks leads to without a gateway. So a public site in your server's own network needs `--allow-private`. If the routes cannot be read, every address is refused.
- **Not covered:** a public-looking address that is reached the way the internet is. That is a network of yours behind a gateway, or behind a VPN that takes all your traffic; what your router forwards from its public address (NAT); inside WSL 2, the Windows machine around it and that machine's neighbours; and IPv4 routes outside the main routing table (policy routing).
- **The native Windows program covers less.** It cannot read the routes. It refuses only the neighbours whose address starts like the one that Windows would call them from: the first 24 bits in IPv4, 64 in IPv6. Any other public-looking neighbour is read like a public page.
- **`--js` runs a stranger's code.** The engine is in a process of its own, which locks itself in before it reads the page. On Linux it has no network, no files, no other processes and no new privileges (seccomp, with some 20 system calls left), and limits on time and memory; for Windows see [above](#-on-windows). If the jail cannot be set up, no script runs. It asks Scry for each URL. Scry checks and fetches them itself, refuses the same addresses as always, also after a redirect or if a name changes where it leads, and tells the page nothing about why. It fetches the scripts that a page names a little before their turn, up to six at once. It keeps connections open for the next request, but only to the same scheme, host, port and address, and it looks the name up and checks the address again for each request. Only the app that you opened with `--allow-private` stays at the address that it had.
- **What scripts can still do:** send what they can read to any public site, in the address of a GET. They can read the page and, with `--allow-private`, whatever that app gives out without a login. Scripts from other companies in the page run too, just as in a browser. So do not use `--js --allow-private` on an app that shows secrets to anyone on your network, unless you trust all of its scripts.
- **`--do` and `--session` act as you.** What a step sends is sent for real. The app's scripts, those of other companies in it too, see what is filled in and can send it on in the address of a GET, as in a browser. The session file signs its reader in: it is made readable by you alone on Linux, and on Windows has the access of its folder. A hidden file, or one in a hidden folder, is not uploaded.
- **Certificates** are checked for issuer, name and dates, against the built-in roots, those that the system trusts for servers, and any file that `--ca-file` or `SCRY_CA_FILE` names. On Linux the system's are the list that its other programs read, such as `/etc/ssl/certs/ca-certificates.crt`, which only root can change; on Windows they are Windows' own. If a company or a virus scanner has put its own there to inspect HTTPS, it can read and change what Scry gets, as with a browser. Revocation is not checked.
- **Page text is untrusted.** It is fenced with a random mark the page cannot guess, and its control and invisible characters are dropped. A page cannot fake a link number: its own `{#7}` is printed as `{#7 }`, and what is not HTML has none, as the first line says. Text that a browser would hide is printed too. The fence reduces prompt injection but does not remove it: treat everything inside the fence, and error messages that quote a server, as untrusted.
- **Limits:** 4 MiB read per reply; about 4,000 characters of text, and as many of links, per call, or 25,000 bytes together with `--max`; five redirects; 30 seconds of network waiting (90 with `--do` or `--session`), and a hard stop 5 seconds later that covers slow name lookups.

Rattle is an unmaintained research preview that has not been security audited. Treat Scry as experimental.

## ⚙️ Where it is going

Today Scry is [`src/main.rs`](src/main.rs) (address checks, HTTP, text, with [form fields](src/forms.rs), [words that touch](src/seams.rs) and [named characters](src/entities.rs) beside it), [`src/conn.rs`](src/conn.rs) (the connection) [`tls/`](tls/src/lib.rs) (a small Rust wrapper around rustls), [`src/js.rs`](src/js.rs) (what a page's scripts may fetch) and [`js/`](js/src/lib.rs) (the script engine and its jail). The plan splits it in three:

<img src="docs/img/how-it-works.svg" alt="Planned design: the agent sends steps; app/ fetches, html/ parses, view/ compacts; one reply returns." width="100%">

One `browse` tool will take a step per line (`open`, `click`, `fill`, …), name controls by number or visible label, stop at the first failed step and return only the final page:

<img src="docs/img/one-call.svg" alt="Planned: four steps go in as one call; one compact page comes back." width="100%">

Version 1 comes with the full benchmark, losses published too. Design, targets, milestones and risks: **[PLAN.md](PLAN.md)**.

## 📄 Licence

[Apache License 2.0](LICENSE). See [NOTICE](NOTICE) and [THIRD-PARTY.md](THIRD-PARTY.md) for what comes from others.

<p align="center">
  Built by <strong>Codemax IT Solutions Pvt. Ltd.</strong> · <a href="https://cdmx.in">cdmx.in</a>
</p>
