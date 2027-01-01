// The parts of a browser that page scripts expect, around linkedom's DOM. The engine gives this only
// __host: url(input, base), fetch(method, url, headers, body), soon(url), random(n), now(), log(text),
// error(text), note(text), cookie(text), save(name, bytes).
// There is nothing else to reach: no socket, no file, no process.
//
// A page's scripts share this world and can change all of it. So nothing here is a check: Scry, which
// they cannot reach, decides what is fetched, and takes what comes out as the page's own words.
import './intl.js';
import './linkedom-fix.js';
import * as linkedom from 'linkedom';
import * as act from './act.js';
const { latin1, toBin, fromBin, bytesOf } = act;

const host = globalThis.__host;
const g = globalThis;
const define = (name, value) => Object.defineProperty(g, name, { value, writable: true, configurable: true });

// ---- time, tasks and timers ----------------------------------------------------------------------
let skipped = 0; // virtual time: waiting for a timer costs nothing
const start = host.now();
const now = () => host.now() - start + skipped;
const realDateNow = Date.now.bind(Date);
Date.now = () => realDateNow() + skipped;

const network = [], tasks = [], timers = new Map();
let nextTimer = 1, fired = 0;
function addTimer(fn, delay, args, every) {
  const id = nextTimer++;
  timers.set(id, { fn, at: now() + Math.max(0, +delay || 0), args, every: every ? Math.max(4, +delay || 0) : 0, runs: 0 });
  return id;
}
define('setTimeout', (fn, delay, ...args) => addTimer(fn, delay, args, false));
define('setInterval', (fn, delay, ...args) => addTimer(fn, delay, args, true));
define('clearTimeout', (id) => { timers.delete(id); });
define('clearInterval', (id) => { timers.delete(id); });
define('setImmediate', (fn, ...args) => addTimer(fn, 0, args, false));
define('requestAnimationFrame', (fn) => addTimer(() => fn(now()), 16, [], false));
define('cancelAnimationFrame', (id) => { timers.delete(id); });
define('requestIdleCallback', (fn) => addTimer(() => fn({ didTimeout: false, timeRemaining: () => 10 }), 1, [], false));
define('cancelIdleCallback', (id) => { timers.delete(id); });
if (!g.queueMicrotask) define('queueMicrotask', (fn) => { Promise.resolve().then(fn); });

// What the page did that has no result here, so that Scry can say that something may be missing.
const missed = { live: false, worker: false, canvas: false, frame: false, deep: false, headers: false };
const report = (where, error) => host.error(`${where}: ${error && (error.stack ? `${error.message}\n${error.stack}` : error.message || error)}`);
// With --do or --session the page is an app that is used: it may send what it wants to where Scry allows.
let app = false;
// A step is being taken, or what it led to is still at work.
let stepping = false;
const guarded = (where, fn) => { try { fn(); } catch (e) { report(where, e); } };

// Nothing can be selected without a layout, but pages ask what is, React at every key that is pressed.
const selection = { anchorNode: null, anchorOffset: 0, focusNode: null, focusOffset: 0, isCollapsed: true, rangeCount: 0, type: 'None', addRange() {}, removeAllRanges() {}, removeRange() {}, collapse() {}, collapseToStart() {}, collapseToEnd() {}, selectAllChildren() {}, setBaseAndExtent() {}, extend() {}, containsNode: () => false, toString: () => '' };

// ---- console -------------------------------------------------------------------------------------
const shown = (a) => { try { return a instanceof Error ? `${a.message}\n${a.stack}` : typeof a === 'object' ? JSON.stringify(a) : String(a); } catch { return '?'; } };
const say = (level) => (...args) => {
  if (level === 'error' || level === 'warn' || level === 'log' || level === 'info') {
    const line = `console.${level}: ${args.map(shown).join(' ').slice(0, 500)}`;
    // For --log. Frameworks catch what a component throws and only print it.
    host.note(line);
    if (level === 'error' || level === 'warn') host[level === 'error' && args.some((a) => a instanceof Error) ? 'error' : 'log'](line);
  }
};
define('console', Object.fromEntries(['log', 'info', 'warn', 'error', 'debug', 'trace', 'group', 'groupCollapsed', 'groupEnd', 'table', 'dir', 'count', 'time', 'timeEnd', 'timeLog', 'assert'].map((n) => [n, say(n)])));

// ---- text, base64, random ------------------------------------------------------------------------
if (!g.TextEncoder) {
  define('TextEncoder', class TextEncoder {
    encode(text = '') {
      const out = [];
      for (const c of String(text)) {
        const n = c.codePointAt(0);
        if (n < 0x80) out.push(n);
        else if (n < 0x800) out.push(0xc0 | (n >> 6), 0x80 | (n & 63));
        else if (n < 0x10000) out.push(0xe0 | (n >> 12), 0x80 | ((n >> 6) & 63), 0x80 | (n & 63));
        else out.push(0xf0 | (n >> 18), 0x80 | ((n >> 12) & 63), 0x80 | ((n >> 6) & 63), 0x80 | (n & 63));
      }
      return new Uint8Array(out);
    }
    get encoding() { return 'utf-8'; }
  });
  define('TextDecoder', class TextDecoder {
    decode(bytes = new Uint8Array()) {
      const b = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes.buffer || bytes);
      let out = '';
      for (let i = 0; i < b.length;) {
        const x = b[i++];
        let n = x, more = x >= 0xf0 ? 3 : x >= 0xe0 ? 2 : x >= 0xc0 ? 1 : 0;
        if (more) n = x & (0x3f >> more);
        while (more--) n = (n << 6) | (b[i++] & 63);
        out += String.fromCodePoint(n > 0x10ffff ? 0xfffd : n);
      }
      return out;
    }
    get encoding() { return 'utf-8'; }
  });
}
const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
if (!g.atob) {
  define('btoa', (text) => {
    let out = '';
    for (let i = 0; i < text.length; i += 3) {
      const [a, b, c] = [text.charCodeAt(i), text.charCodeAt(i + 1), text.charCodeAt(i + 2)];
      const n = (a << 16) | ((b || 0) << 8) | (c || 0);
      out += B64[n >> 18] + B64[(n >> 12) & 63] + (i + 1 < text.length ? B64[(n >> 6) & 63] : '=') + (i + 2 < text.length ? B64[n & 63] : '=');
    }
    return out;
  });
  define('atob', (text) => {
    let bits = 0, held = 0, out = '';
    for (const c of String(text).replace(/[=\s]/g, '')) {
      held = (held << 6) | B64.indexOf(c);
      if ((bits += 6) >= 8) out += String.fromCharCode((held >> (bits -= 8)) & 255);
    }
    return out;
  });
}
const random = (array) => {
  const bytes = new Uint8Array(array.buffer, array.byteOffset, array.byteLength);
  bytes.set(host.random(bytes.length));
  return array;
};
// SHA-256, which sign-ins with PKCE ask of the browser. Its numbers are the first 32 bits of the fractions of
// the square and cube roots of the first primes.
function sha256(data) {
  const primes = [];
  for (let n = 2; primes.length < 64; n++) if (primes.every((p) => n % p)) primes.push(n);
  const fraction = (x) => ((x - Math.floor(x)) * 2 ** 32) | 0;
  const K = primes.map((p) => fraction(Math.cbrt(p))), H = primes.slice(0, 8).map((p) => fraction(Math.sqrt(p)));
  const size = ((data.length + 9 + 63) >> 6) << 6;
  const block = new Uint8Array(size);
  block.set(data);
  block[data.length] = 0x80;
  const view = new DataView(block.buffer);
  view.setUint32(size - 8, Math.floor(data.length / 2 ** 29));
  view.setUint32(size - 4, data.length << 3);
  const w = new Int32Array(64), turn = (x, n) => (x >>> n) | (x << (32 - n));
  for (let at = 0; at < size; at += 64) {
    for (let i = 0; i < 64; i++) w[i] = i < 16 ? view.getInt32(at + 4 * i) : w[i - 16] + (turn(w[i - 15], 7) ^ turn(w[i - 15], 18) ^ (w[i - 15] >>> 3)) + w[i - 7] + (turn(w[i - 2], 17) ^ turn(w[i - 2], 19) ^ (w[i - 2] >>> 10));
    let v = H.slice();
    for (let i = 0; i < 64; i++) {
      const [a, b, c, d, e, f, j, h] = v;
      const one = (h + (turn(e, 6) ^ turn(e, 11) ^ turn(e, 25)) + ((e & f) ^ (~e & j)) + K[i] + w[i]) | 0;
      const two = (turn(a, 2) ^ turn(a, 13) ^ turn(a, 22)) + ((a & b) ^ (a & c) ^ (b & c));
      v = [(one + two) | 0, a, b, c, (d + one) | 0, e, f, j];
    }
    v.forEach((x, i) => { H[i] = (H[i] + x) | 0; });
  }
  const out = new DataView(new ArrayBuffer(32));
  H.forEach((x, i) => out.setInt32(4 * i, x));
  return out.buffer;
}
define('crypto', {
  subtle: {
    digest(algorithm, data) {
      if (String(algorithm?.name || algorithm).toUpperCase() !== 'SHA-256') return Promise.reject(new g.DOMException('only SHA-256 is here', 'NotSupportedError'));
      return Promise.resolve(sha256(new Uint8Array(ArrayBuffer.isView(data) ? data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength) : data)));
    },
  },
  getRandomValues: random,
  randomUUID: () => {
    const h = [...random(new Uint8Array(16))].map((b, i) => ((i === 6 ? (b & 15) | 64 : i === 8 ? (b & 63) | 128 : b) + 256).toString(16).slice(1)).join('');
    return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
  },
});
if (!g.structuredClone) define('structuredClone', (v) => (v === undefined ? v : JSON.parse(JSON.stringify(v))));

// ---- URL ------------------------------------------------------------------------------------------
class URLSearchParams {
  constructor(init = '') {
    this._list = [];
    this._changed = null;
    if (typeof init === 'string') {
      for (const part of init.replace(/^\?/, '').split('&')) {
        if (!part) continue;
        const at = part.indexOf('=');
        const decode = (s) => { try { return decodeURIComponent(s.replace(/\+/g, ' ')); } catch { return s; } };
        this._list.push(at < 0 ? [decode(part), ''] : [decode(part.slice(0, at)), decode(part.slice(at + 1))]);
      }
    } else for (const [k, v] of Array.isArray(init) ? init : typeof init[Symbol.iterator] === 'function' ? init : Object.entries(init)) this._list.push([String(k), String(v)]);
  }
  _touch() { if (this._changed) this._changed(this.toString()); }
  append(k, v) { this._list.push([String(k), String(v)]); this._touch(); }
  delete(k) { this._list = this._list.filter(([n]) => n !== k); this._touch(); }
  get(k) { const e = this._list.find(([n]) => n === k); return e ? e[1] : null; }
  getAll(k) { return this._list.filter(([n]) => n === k).map((e) => e[1]); }
  has(k) { return this._list.some(([n]) => n === k); }
  set(k, v) { const i = this._list.findIndex(([n]) => n === k); if (i < 0) this._list.push([k, String(v)]); else { this._list[i] = [k, String(v)]; this._list = this._list.filter(([n], j) => n !== k || j === i); } this._touch(); }
  sort() { this._list.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)); this._touch(); }
  forEach(fn, self) { for (const [k, v] of this._list) fn.call(self, v, k, this); }
  *entries() { for (const e of this._list) yield [e[0], e[1]]; }
  *keys() { for (const e of this._list) yield e[0]; }
  *values() { for (const e of this._list) yield e[1]; }
  [Symbol.iterator]() { return this.entries(); }
  get size() { return this._list.length; }
  toString() { const enc = (s) => encodeURIComponent(s).replace(/%20/g, '+'); return this._list.map(([k, v]) => `${enc(k)}=${enc(v)}`).join('&'); }
}
class URL {
  constructor(input, base) {
    const parts = host.url(String(input), base === undefined ? '' : String(base));
    if (!parts) throw new TypeError(`Invalid URL: ${input}`);
    this._set(parts);
  }
  _set([href, protocol, username, password, hostname, port, pathname, search, hash]) {
    Object.assign(this, { _protocol: protocol, _username: username, _password: password, _hostname: hostname, _port: port, _pathname: pathname, _hash: hash, _search: search });
    this._params = new URLSearchParams(search);
    this._params._changed = (s) => { this._search = s ? `?${s}` : ''; };
  }
  static canParse(input, base) { return !!host.url(String(input), base === undefined ? '' : String(base)); }
  static parse(input, base) { try { return new URL(input, base); } catch { return null; } }
  static revokeObjectURL() {}
  get protocol() { return this._protocol; }
  get username() { return this._username; }
  get password() { return this._password; }
  get hostname() { return this._hostname; }
  get port() { return this._port; }
  get host() { return this._port ? `${this._hostname}:${this._port}` : this._hostname; }
  get origin() { return /^(https?|wss?):$/.test(this._protocol) ? `${this._protocol}//${this.host}` : 'null'; }
  get pathname() { return this._pathname; }
  set pathname(v) { this._pathname = String(v).startsWith('/') ? String(v) : `/${v}`; }
  get search() { return this._search; }
  set search(v) { this._set(host.url(this.href.split(/[?#]/)[0] + (v && !String(v).startsWith('?') ? '?' : '') + v + this._hash, '')); }
  get searchParams() { return this._params; }
  get hash() { return this._hash; }
  set hash(v) { this._hash = v ? (String(v).startsWith('#') ? String(v) : `#${v}`) : ''; }
  get href() { return this._protocol === 'data:' || this._protocol === 'blob:' ? this._protocol + this._pathname : `${this._protocol}//${this._username ? `${this._username}@` : ''}${this.host}${this._pathname}${this._search}${this._hash}`; }
  set href(v) { const p = host.url(String(v), ''); if (!p) throw new TypeError('Invalid URL'); this._set(p); }
  toString() { return this.href; }
  toJSON() { return this.href; }
}
define('URL', URL);
define('URLSearchParams', URLSearchParams);

// ---- abort, headers, fetch, XHR ------------------------------------------------------------------
const { Event, EventTarget, CustomEvent } = linkedom;
class DOMException extends Error { constructor(message = '', name = 'Error') { super(message); this.name = name; } }
if (!g.DOMException) define('DOMException', DOMException);
class AbortSignal {
  constructor() { this.aborted = false; this.reason = undefined; this.onabort = null; this._on = new Set(); }
  addEventListener(type, fn) { if (type === 'abort') this._on.add(fn); }
  removeEventListener(type, fn) { this._on.delete(fn); }
  dispatchEvent() { return true; }
  throwIfAborted() { if (this.aborted) throw this.reason; }
  _abort(reason) {
    if (this.aborted) return;
    this.aborted = true;
    this.reason = reason === undefined ? new g.DOMException('The operation was aborted.', 'AbortError') : reason;
    const event = { type: 'abort', target: this };
    if (this.onabort) guarded('abort', () => this.onabort(event));
    for (const fn of this._on) guarded('abort', () => (fn.handleEvent ? fn.handleEvent(event) : fn(event)));
  }
  static abort(reason) { const s = new AbortSignal(); s._abort(reason); return s; }
  static timeout(ms) { const s = new AbortSignal(); g.setTimeout(() => s._abort(new g.DOMException('timed out', 'TimeoutError')), ms); return s; }
  static any(signals) { const s = new AbortSignal(); for (const x of signals) { if (x.aborted) s._abort(x.reason); else x.addEventListener('abort', () => s._abort(x.reason)); } return s; }
}
define('AbortSignal', AbortSignal);
define('AbortController', class AbortController { constructor() { this.signal = new AbortSignal(); } abort(reason) { this.signal._abort(reason); } });

// A header that a script sets is not sent. Without these the answer is most likely the same.
const dropped = (name) => { if (!/^(accept.*|content-type|cache-control|pragma|if-.*|x-requested-with|user-agent)$/i.test(name)) missed.headers = true; };
class Headers {
  constructor(init) {
    this._map = new Map();
    if (init) for (const [k, v] of init instanceof Headers ? init : Array.isArray(init) ? init : Object.entries(init)) this.append(k, v);
  }
  append(k, v) { const key = String(k).toLowerCase(); this._map.set(key, this._map.has(key) ? `${this._map.get(key)}, ${v}` : String(v)); }
  set(k, v) { this._map.set(String(k).toLowerCase(), String(v)); }
  get(k) { const v = this._map.get(String(k).toLowerCase()); return v === undefined ? null : v; }
  has(k) { return this._map.has(String(k).toLowerCase()); }
  delete(k) { this._map.delete(String(k).toLowerCase()); }
  forEach(fn, self) { for (const [k, v] of this._map) fn.call(self, v, k, this); }
  entries() { return this._map.entries(); }
  keys() { return this._map.keys(); }
  values() { return this._map.values(); }
  [Symbol.iterator]() { return this._map.entries(); }
}
define('Headers', Headers);
// `_bin` holds a body that is not text, byte for byte.
class Body {
  _take() { this.bodyUsed = true; return Promise.resolve(this._bin !== undefined ? fromBin(this._bin) : this._body == null ? '' : this._body instanceof g.Blob ? fromBin(this._body._bin) : String(this._body)); }
  _bytes() { this.bodyUsed = true; return this._bin !== undefined ? this._bin : encodeOf(this._body); }
  text() { return this._take(); }
  json() { return this._take().then(JSON.parse); }
  arrayBuffer() { return Promise.resolve(bytesOf(this._bytes()).buffer); }
  blob() { const type = this.headers.get('content-type') || ''; return Promise.resolve(Object.assign(new g.Blob([], { type }), { _bin: this._bytes() })); }
  formData() { return this._take().then((t) => { const f = new g.FormData(); for (const [k, v] of new URLSearchParams(t)) f.append(k, v); return f; }); }
}
const encodeOf = (body) => act.encodeBody(body)[0];
class Request extends Body {
  constructor(input, init = {}) {
    super();
    const from = input instanceof Request ? input : null;
    this.url = new URL(from ? from.url : String(input), g.location.href).href;
    this.method = String(init.method || (from && from.method) || 'GET').toUpperCase();
    this.headers = new Headers(init.headers || (from && from.headers));
    this._body = init.body !== undefined ? init.body : from && from._body;
    this.body = this._body == null ? null : this._body;
    this.signal = init.signal || (from && from.signal) || new AbortSignal();
    this.credentials = init.credentials || 'same-origin';
    this.mode = init.mode || 'cors';
    this.redirect = init.redirect || 'follow';
    this.cache = init.cache || 'default';
  }
  clone() { return new Request(this); }
}
class Response extends Body {
  constructor(body = null, init = {}) {
    super();
    this._body = body;
    this.status = init.status === undefined ? 200 : init.status;
    this.statusText = init.statusText || '';
    this.headers = new Headers(init.headers);
    this.url = init.url || '';
    this.redirected = !!init.redirected;
    this.type = 'basic';
    this.bodyUsed = false;
  }
  get ok() { return this.status >= 200 && this.status < 300; }
  get body() {
    if (this._body == null && this._bin === undefined) return null;
    return this._stream ||= new g.ReadableStream({ start: (c) => { c.enqueue(bytesOf(this._bin !== undefined ? this._bin : encodeOf(this._body))); c.close(); } });
  }
  clone() { return Object.assign(new Response(this._body, this), { _bin: this._bin }); }
  static json(data, init) { return new Response(JSON.stringify(data), { ...init, headers: { 'content-type': 'application/json' } }); }
  static error() { return new Response(null, { status: 0 }); }
}
define('Request', Request);
define('Response', Response);
// Enough of streams for what reads a response piece by piece, and for frameworks that hand a page its data
// through one, as Next.js does. Everything is queued at once: nothing holds a source back.
if (!g.ReadableStream) define('ReadableStream', class ReadableStream {
  constructor(source = {}) {
    const queue = [], waiting = [];
    let closed = false, failed;
    const serve = () => {
      while (waiting.length && (queue.length || closed || failed !== undefined)) {
        const [yes, no] = waiting.shift();
        if (queue.length) yes({ value: queue.shift(), done: false }); else if (failed !== undefined) no(failed); else yes({ value: undefined, done: true });
      }
    };
    const controller = { desiredSize: 1, enqueue: (chunk) => { queue.push(chunk); serve(); }, close: () => { closed = true; serve(); }, error: (e) => { failed = e; serve(); } };
    this.locked = false;
    this._read = () => new Promise((yes, no) => {
      waiting.push([yes, no]);
      if (!queue.length && !closed && source.pull) source.pull(controller);
      serve();
    });
    this.cancel = (reason) => { closed = true; queue.length = 0; source.cancel?.(reason); serve(); return Promise.resolve(); };
    source.start?.(controller);
  }
  getReader() {
    this.locked = true;
    return { read: this._read, cancel: this.cancel, releaseLock: () => { this.locked = false; } };
  }
  tee() {
    const reader = this.getReader(), ends = [];
    const out = [0, 1].map(() => new g.ReadableStream({ start: (c) => { ends.push(c); } }));
    const pump = () => reader.read().then(({ value, done }) => {
      for (const end of ends) if (done) end.close(); else end.enqueue(value);
      if (!done) pump();
    }, (e) => { for (const end of ends) end.error(e); });
    pump();
    return out;
  }
  async *[Symbol.asyncIterator]() {
    for (const reader = this.getReader(); ;) {
      const { value, done } = await reader.read();
      if (done) return;
      yield value;
    }
  }
});
// What the server sets for scripts to read, such as a token against forged requests.
let jar = '';
// One request, through Scry. Gives null if it was not made.
function ask(method, url, headers, body) {
  const blob = url.startsWith('blob:') && blobs.get(url);
  if (blob) return { status: 200, url, headers: new Headers({ 'content-type': blob.type }), text: fromBin(blob._bin), bin: blob._bin };
  if (url.startsWith('data:')) {
    const comma = url.indexOf(',');
    const meta = url.slice(5, comma);
    const bin = meta.endsWith(';base64') ? g.atob(decodeURIComponent(url.slice(comma + 1))) : toBin(decodeURIComponent(url.slice(comma + 1)));
    return { status: 200, url, headers: new Headers({ 'content-type': meta.replace(/;base64$/, '') }), text: fromBin(bin), bin };
  }
  const lines = app ? [...headers].map(([k, v]) => `${k}: ${v}`.replace(/[\r\n]+/g, ' ')).join('\n') : '';
  const [status, at, type, content, head, cookie, binary] = host.fetch(method, url, lines, app ? body : '');
  if (!status) return null;
  if (app) jar = cookie;
  const reply = new Headers();
  for (const line of head.split('\n')) { const colon = line.indexOf(':'); if (colon > 0) reply.append(line.slice(0, colon), line.slice(colon + 1).trim()); }
  if (!reply.has('content-type')) reply.set('content-type', type);
  return { status, url: at, headers: reply, text: binary ? fromBin(content) : content, bin: binary ? content : undefined };
}
define('fetch', (input, init) => new Promise((resolve, reject) => {
  let request, payload;
  try {
    request = new Request(input, init);
    let type;
    [payload, type] = act.encodeBody(request._body);
    if (type && !request.headers.has('content-type')) request.headers.set('content-type', type);
  } catch (e) { reject(e); return; }
  if (!app) for (const name of request.headers.keys()) dropped(name);
  network.push(() => {
    if (request.signal.aborted) { reject(request.signal.reason); return; }
    const got = ask(request.method, request.url, request.headers, payload);
    if (!got) { reject(new TypeError('Failed to fetch')); return; }
    const response = new Response(got.text, { status: got.status, url: got.url, redirected: got.url !== request.url });
    response.headers = got.headers;
    response._bin = got.bin;
    resolve(response);
  });
}));
define('Blob', class Blob {
  constructor(parts = [], o = {}) {
    this._bin = [...parts].map((p) => (p instanceof g.Blob ? p._bin : p instanceof ArrayBuffer ? latin1(new Uint8Array(p)) : ArrayBuffer.isView(p) ? latin1(new Uint8Array(p.buffer, p.byteOffset, p.byteLength)) : toBin(String(p)))).join('');
    this.type = o.type || '';
  }
  get size() { return this._bin.length; }
  text() { return Promise.resolve(fromBin(this._bin)); }
  arrayBuffer() { return Promise.resolve(bytesOf(this._bin).buffer); }
  slice(a, b, type = this.type) { return Object.assign(new g.Blob([], { type }), { _bin: this._bin.slice(a, b) }); }
});
define('File', class File extends g.Blob { constructor(parts, name, o = {}) { super(parts, o); this.name = name; this.lastModified = o.lastModified || 0; } });
define('FileReader', class FileReader {
  constructor() { this.result = null; this.readyState = 0; this._on = []; }
  addEventListener(type, fn) { this._on.push([type, fn]); }
  removeEventListener(type, fn) { this._on = this._on.filter(([t, f]) => t !== type || f !== fn); }
  _read(make) {
    g.setTimeout(() => {
      this.result = make(); this.readyState = 2;
      for (const type of ['load', 'loadend']) {
        const event = { type, target: this };
        if (this[`on${type}`]) this[`on${type}`](event);
        for (const [t, fn] of this._on) if (t === type) fn(event);
      }
    }, 0);
  }
  readAsText(b) { this._read(() => fromBin(b._bin)); }
  readAsBinaryString(b) { this._read(() => b._bin); }
  readAsArrayBuffer(b) { this._read(() => bytesOf(b._bin).buffer); }
  readAsDataURL(b) { this._read(() => `data:${b.type || 'application/octet-stream'};base64,${g.btoa(b._bin)}`); }
});
define('FormData', class FormData {
  constructor(form, submitter) { this._l = form ? act.entries(form, submitter) : []; }
  append(k, v, name) { this._l.push([String(k), v instanceof g.Blob ? (name !== undefined || !v.name ? Object.assign(new g.File([], name ?? 'blob', { type: v.type }), { _bin: v._bin }) : v) : String(v)]); }
  get(k) { const e = this._l.find((x) => x[0] === k); return e ? e[1] : null; }
  getAll(k) { return this._l.filter((x) => x[0] === k).map((x) => x[1]); }
  set(k, v, name) { this.delete(k); this.append(k, v, name); }
  has(k) { return this._l.some((x) => x[0] === k); }
  delete(k) { this._l = this._l.filter((x) => x[0] !== k); }
  forEach(fn, self) { for (const [k, v] of this._l) fn.call(self, v, k, this); }
  *entries() { for (const [k, v] of this._l) yield [k, v]; }
  *keys() { for (const [k] of this._l) yield k; }
  *values() { for (const [, v] of this._l) yield v; }
  [Symbol.iterator]() { return this.entries(); }
});
const blobs = new Map();
URL.createObjectURL = (blob) => { const url = `blob:scry/${blobs.size + 1}`; blobs.set(url, blob); return url; };

class XMLHttpRequestEventTarget extends EventTarget {}
define('XMLHttpRequestEventTarget', XMLHttpRequestEventTarget);
class XMLHttpRequest extends XMLHttpRequestEventTarget {
  constructor() {
    super();
    this.readyState = 0; this.status = 0; this.statusText = ''; this.responseType = ''; this.responseText = ''; this.response = '';
    this.responseURL = ''; this.timeout = 0; this.withCredentials = false; this._reply = new Headers();
    this.upload = { addEventListener() {}, removeEventListener() {} };
    for (const n of ['onreadystatechange', 'onload', 'onloadend', 'onerror', 'onabort', 'ontimeout', 'onprogress']) this[n] = null;
  }
  // Real events, because zone.js (Angular) patches EventTarget and expects XHR to be one.
  _emit(type) {
    const event = new (g.Event || Event)(type);
    Object.assign(event, { loaded: this.responseText.length, total: this.responseText.length, lengthComputable: true });
    const own = this[`on${type}`];
    if (typeof own === 'function') guarded(`xhr ${type}`, () => own.call(this, event));
    guarded(`xhr ${type}`, () => this.dispatchEvent(event));
  }
  open(method, url) { this._method = String(method).toUpperCase(); this._url = new URL(String(url), g.location.href).href; this._sent = new Headers(); this._aborted = false; this.readyState = 1; this._emit('readystatechange'); }
  setRequestHeader(name, value) { if (app) this._sent.append(name, value); else dropped(name); }
  overrideMimeType() {}
  getAllResponseHeaders() { return [...this._reply].map(([k, v]) => `${k}: ${v}\r\n`).join(''); }
  getResponseHeader(name) { return this._reply.get(name); }
  abort() { this._aborted = true; this.readyState = 0; this._emit('abort'); this._emit('loadend'); }
  send(body) {
    const [payload, type] = act.encodeBody(body);
    if (type && !this._sent.has('content-type')) this._sent.set('content-type', type);
    network.push(() => {
      if (this._aborted) return;
      const got = ask(this._method, this._url, this._sent, payload);
      this.readyState = 4;
      if (got) {
        this.status = got.status; this.responseURL = got.url; this.responseText = got.text; this._reply = got.headers;
        const bytes = () => (got.bin !== undefined ? got.bin : toBin(got.text));
        if (this.responseType === 'json') { try { this.response = JSON.parse(got.text); } catch { this.response = null; } }
        else if (this.responseType === 'arraybuffer') this.response = bytesOf(bytes()).buffer;
        else if (this.responseType === 'blob') this.response = Object.assign(new g.Blob([], { type: got.headers.get('content-type') || '' }), { _bin: bytes() });
        else this.response = got.text;
        this._emit('readystatechange'); this._emit('load');
      } else { this._emit('readystatechange'); this._emit('error'); }
      this._emit('loadend');
    });
  }
}
Object.assign(XMLHttpRequest, { UNSENT: 0, OPENED: 1, HEADERS_RECEIVED: 2, LOADING: 3, DONE: 4 });
define('XMLHttpRequest', XMLHttpRequest);

// ---- things a page may open, which lead nowhere here ----------------------------------------------
class Dead extends EventTarget { constructor() { super(); this.readyState = 0; } send() {} close() {} postMessage() {} terminate() {} }
define('WebSocket', Object.assign(class WebSocket extends Dead { constructor() { super(); missed.live = true; } }, { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 }));
define('EventSource', class EventSource extends Dead { constructor() { super(); missed.live = true; } });
define('Worker', class Worker extends Dead { constructor() { super(); missed.worker = true; } });
define('BroadcastChannel', class BroadcastChannel extends Dead {});
define('MessageChannel', class MessageChannel {
  constructor() {
    const port = () => ({ onmessage: null, _peer: null, _on: [], start() {}, close() {}, addEventListener(t, f) { this._on.push(f); }, removeEventListener() {}, postMessage(data) {
      const to = this._peer;
      tasks.push(() => { const e = { data, target: to }; if (to.onmessage) to.onmessage(e); for (const f of to._on) f(e); });
    } });
    this.port1 = port(); this.port2 = port(); this.port1._peer = this.port2; this.port2._peer = this.port1;
  }
});

// ---- the page --------------------------------------------------------------------------------------
let pageURL, document, currentScript = null, writeAfter = null;
// Where the page has been within itself, and where in that it is.
let past = [], here = 0;
// Whether there ever was a <base>, which most pages have not. Looking for one takes a walk through the whole
// page, and scripts want to know at every address that they read. The parser makes elements here too.
let based = false;
for (let kind = Object.getPrototypeOf(linkedom.parseHTML('').document); kind; kind = Object.getPrototypeOf(kind)) {
  const make = Object.getOwnPropertyDescriptor(kind, 'createElement');
  if (make) Object.defineProperty(kind, 'createElement', { ...make, value(name, options) { based ||= /^base$/i.test(name); return make.value.call(this, name, options); } });
}
const shadows = new Map(); // each shadow tree, by the element it belongs to
const made = []; // script and link elements that page code created, which load once they are in the page

function storage(from) {
  const map = new Map(Object.entries(from || {}));
  const methods = { getItem: (k) => (map.has(String(k)) ? map.get(String(k)) : null), setItem: (k, v) => { map.set(String(k), String(v)); }, removeItem: (k) => { map.delete(String(k)); }, clear: () => map.clear(), key: (i) => [...map.keys()][i] ?? null, get length() { return map.size; }, _all: () => Object.fromEntries(map) };
  // Pages also write and read the keys as properties.
  return new Proxy(methods, {
    get: (t, k) => (k in t ? t[k] : map.get(k)),
    set: (t, k, v) => { map.set(String(k), String(v)); return true; },
    deleteProperty: (t, k) => { map.delete(k); return true; },
    ownKeys: () => [...map.keys()],
    getOwnPropertyDescriptor: (t, k) => (map.has(k) ? { value: map.get(k), writable: true, enumerable: true, configurable: true } : undefined),
  });
}
function matchMedia(query) {
  const width = 1280;
  const min = /min-width:\s*([\d.]+)(px|em|rem)/.exec(query), max = /max-width:\s*([\d.]+)(px|em|rem)/.exec(query);
  const px = (m) => +m[1] * (m[2] === 'px' ? 1 : 16);
  const matches = !/prefers-color-scheme:\s*dark|prefers-reduced-motion:\s*reduce|print|hover:\s*none|pointer:\s*coarse/.test(query) && (!min || width >= px(min)) && (!max || width <= px(max));
  return { matches, media: query, onchange: null, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {}, dispatchEvent: () => false };
}

function go(target, again) {
  const next = new URL(String(target), pageURL.href);
  if (!again && next.origin === pageURL.origin && next.pathname === pageURL.pathname && next.search === pageURL.search) {
    if (next.hash !== pageURL.hash) {
      past.splice(++here, Infinity, { state: null, url: next });
      tasks.push(() => { g.dispatchEvent(new g.PopStateEvent('popstate', { state: null })); g.dispatchEvent(new g.Event('hashchange')); });
    }
    pageURL = next;
    return;
  }
  // Without an app Scry says so, and does not follow.
  g.__navigate = { method: 'GET', url: next.href, type: '', body: '' };
}

g.__load = (url, html, used, cookie, stored) => {
  app = used;
  jar = cookie;
  const kept = stored ? JSON.parse(stored) : {};
  pageURL = new URL(url);
  const window = linkedom.parseHTML(html);
  document = window.document;
  // linkedom takes the body to be whatever follows the head, and makes a new, empty one if that is
  // anything else. The standard says: the first child of <html> that is a body.
  const child = (name) => { for (let e = document.documentElement && document.documentElement.firstElementChild; e; e = e.nextElementSibling) if (e.localName === name) return e; return null; };
  Object.defineProperty(document, 'head', { configurable: true, get: () => child('head') });
  Object.defineProperty(document, 'body', { configurable: true, get: () => child('body') });
  if (!document.documentElement) document.appendChild(document.createElement('html'));
  if (!document.body) document.documentElement.appendChild(document.createElement('body'));
  if (!document.head) document.documentElement.insertBefore(document.createElement('head'), document.body);
  // Frameworks ask the document which events there are. React takes one without `input` for an old
  // Internet Explorer, and calls what only that had.
  for (const name of ['oninput', 'onchange']) if (!(name in document)) document[name] = null;

  for (const name of Object.keys(linkedom)) if (/^[A-Z]/.test(name) && !(name in g && name !== 'Event' && name !== 'EventTarget')) define(name, linkedom[name]);
  for (const name of ['Node', 'Element', 'Text', 'Comment', 'DocumentFragment', 'ShadowRoot', 'Attr', 'CharacterData', 'DocumentType', 'Range', 'MutationObserver', 'NodeList', 'HTMLCollection', 'CSSStyleDeclaration', 'SVGElement', 'customElements', 'Image', 'DOMParser', 'NodeFilter', 'InputEvent', 'KeyboardEvent', 'MouseEvent', 'FocusEvent', 'PointerEvent']) {
    if (!(name in g)) { let v; try { v = window[name]; } catch { v = undefined; } if (v !== undefined) define(name, v); }
  }
  define('Event', window.Event || Event);
  define('CustomEvent', CustomEvent);
  for (const name of ['KeyboardEvent', 'MouseEvent', 'FocusEvent', 'PointerEvent', 'PopStateEvent', 'HashChangeEvent', 'MessageEvent', 'ErrorEvent', 'PromiseRejectionEvent', 'TransitionEvent', 'AnimationEvent', 'UIEvent', 'WheelEvent', 'TouchEvent', 'DragEvent', 'ClipboardEvent', 'SubmitEvent', 'BeforeUnloadEvent']) if (!(name in g)) define(name, class extends g.Event { constructor(type, init = {}) { super(type, init); Object.assign(this, { detail: init.detail, key: init.key, state: init.state, data: init.data }); } });
  for (const name of ['HTMLIFrameElement', 'HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLAnchorElement', 'HTMLDivElement', 'HTMLButtonElement', 'HTMLFormElement', 'HTMLScriptElement', 'HTMLLinkElement', 'HTMLStyleElement', 'HTMLImageElement', 'HTMLCanvasElement', 'HTMLVideoElement', 'HTMLTemplateElement', 'HTMLSlotElement', 'HTMLOptionElement', 'HTMLLabelElement', 'SVGElement', 'HTMLUnknownElement', 'SVGGraphicsElement', 'SVGSVGElement', 'SVGAElement', 'SVGPathElement', 'Storage', 'HTMLBodyElement', 'HTMLHeadElement', 'HTMLHtmlElement']) if (!g[name]) define(name, class {});

  // By this name frameworks tell an element from plain data, which they would copy.
  for (const name of Object.getOwnPropertyNames(g)) if (/^(HTML|SVG|Node|Element|Text|Comment|Document|ShadowRoot|Attr|Event|CSSStyle)/.test(name) && typeof g[name] === 'function' && g[name].prototype) {
    if (!Object.hasOwn(g[name].prototype, Symbol.toStringTag)) Object.defineProperty(g[name].prototype, Symbol.toStringTag, { configurable: true, value: name });
  }

  // Pages use an element's id as a name for it.
  for (const element of document.querySelectorAll('[id]')) if (!(element.id in g)) define(element.id, element);

  define('window', g); define('self', g); define('top', g); define('parent', g); define('frames', g); define('globalThis', g);
  define('document', document);
  Object.defineProperty(document, 'defaultView', { configurable: true, get: () => g });
  const target = new EventTarget();
  define('addEventListener', (...a) => target.addEventListener(...a));
  define('removeEventListener', (...a) => target.removeEventListener(...a));
  define('dispatchEvent', (e) => { const own = g[`on${e.type}`]; if (typeof own === 'function') guarded(`window on${e.type}`, () => own.call(g, e)); return target.dispatchEvent(e); });
  // What happens to an element reaches the window too, where some pages listen for all clicks and keys.
  target._as = g;
  document._getParent = () => target;
  define('postMessage', (data) => tasks.push(() => { const e = new g.Event('message'); Object.defineProperties(e, { data: { value: data }, origin: { value: pageURL.origin }, source: { value: g } }); g.dispatchEvent(e); }));

  const location = {
    assign: (u) => go(u), replace: (u) => go(u), reload() { if (app) go(pageURL.href, true); }, toString: () => pageURL.href,
    get href() { return pageURL.href; }, set href(v) { go(v); },
    get protocol() { return pageURL.protocol; }, get host() { return pageURL.host; }, get hostname() { return pageURL.hostname; },
    get port() { return pageURL.port; }, get origin() { return pageURL.origin; }, get pathname() { return pageURL.pathname; }, set pathname(v) { go(v); },
    get search() { return pageURL.search; }, set search(v) { go(pageURL.pathname + v); }, get hash() { return pageURL.hash; }, set hash(v) { const u = new URL(pageURL.href); u.hash = v; go(u.href); },
    ancestorOrigins: [],
  };
  Object.defineProperty(g, 'location', { configurable: true, get: () => location, set: (v) => go(v) });
  Object.defineProperty(document, 'location', { configurable: true, get: () => location, set: (v) => go(v) });
  for (const [name, value] of Object.entries({ URL: () => pageURL.href, documentURI: () => pageURL.href, baseURI: () => { const b = based && document.querySelector('base[href]'); return b ? new URL(b.getAttribute('href'), pageURL.href).href : pageURL.href; }, referrer: () => '', domain: () => pageURL.hostname, visibilityState: () => 'visible', hidden: () => false, currentScript: () => currentScript, characterSet: () => 'UTF-8', compatMode: () => 'CSS1Compat', activeElement: () => document.body, scrollingElement: () => document.documentElement })) {
    Object.defineProperty(document, name, { configurable: true, get: value });
  }
  let readyState = 'loading';
  Object.defineProperty(document, 'readyState', { configurable: true, get: () => readyState });
  g.__ready = (state) => {
    readyState = state === 'load' ? 'complete' : 'interactive';
    const event = new g.Event('readystatechange'); guarded('readystatechange', () => document.dispatchEvent(event));
    if (state === 'DOMContentLoaded') { guarded('forms', () => document.forms); const e = new g.Event(state); guarded(state, () => document.dispatchEvent(e)); guarded(state, () => g.dispatchEvent(new g.Event(state))); }
    else {
      const onload = document.body?.getAttribute('onload');
      if (onload && !g.onload) guarded('body onload', () => { g.onload = new g.Function('event', onload); });
      guarded('load', () => g.dispatchEvent(new g.Event('load'))); guarded('pageshow', () => g.dispatchEvent(new g.Event('pageshow')));
    }
  };
  Object.defineProperty(document, 'cookie', { configurable: true, get: () => jar, set: (v) => {
    const pair = String(v).split(';')[0];
    const name = pair.split('=')[0];
    const gone = /;\s*max-age\s*=\s*(0|-)|;\s*expires\s*=[^;]*\b19[0-9]{2}\b/i.test(String(v));
    jar = [...jar.split('; ').filter((p) => p && p.split('=')[0] !== name), ...(gone ? [] : [pair])].join('; ');
    if (app) host.cookie(String(v).replace(/[\r\n]+/g, ' '));
  } });
  document.write = document.writeln = (...parts) => {
    const holder = document.createElement('div');
    holder.innerHTML = parts.join('');
    const added = holder.querySelectorAll('script, link');
    let after = writeAfter || currentScript;
    for (const node of [...holder.childNodes]) {
      if (after && after.parentNode) after.parentNode.insertBefore(node, after.nextSibling); else document.body.appendChild(node);
      after = node;
    }
    writeAfter = after;
    // They run before the next script of the page, as that may need them.
    for (const element of added) if (element.localName === 'script') run(element); else made.push(element);
  };
  const create = document.createElement.bind(document);
  document.createElement = (name, options) => {
    const element = create(name, options);
    const lower = String(name).toLowerCase();
    if (lower === 'script' || lower === 'link') made.push(element);
    return element;
  };
  document.implementation = {
    hasFeature: () => true,
    createHTMLDocument: (title) => new linkedom.DOMParser().parseFromString(`<!doctype html><html><head>${title === undefined ? '' : `<title>${esc(title)}</title>`}</head><body></body></html>`, 'text/html'),
    createDocument: () => new linkedom.DOMParser().parseFromString('<root/>', 'text/xml'),
  };
  document.adoptedStyleSheets = [];
  document.hasFocus = () => true;
  document.elementFromPoint = () => null;
  document.getSelection = () => selection;
  document.fonts = { ready: Promise.resolve(), load: () => Promise.resolve([]), check: () => true, addEventListener() {}, removeEventListener() {}, add() {} };
  document.startViewTransition = undefined;

  past = [{ state: null, url: pageURL }];
  here = 0;
  const entry = (state, u) => ({ state, url: u != null ? new URL(String(u), pageURL.href) : pageURL });
  define('history', {
    scrollRestoration: 'auto',
    get state() { return past[here].state; },
    get length() { return past.length; },
    pushState(state, title, u) { past.splice(++here, Infinity, entry(state, u)); pageURL = past[here].url; },
    replaceState(state, title, u) { past[here] = entry(state, u); pageURL = past[here].url; },
    // Within what this page itself put there. The pages before it are not kept.
    go(by = 0) {
      if (!by || !past[here + by]) return;
      tasks.push(() => {
        if (!past[here + by]) return;
        const old = pageURL;
        pageURL = past[here += by].url;
        g.dispatchEvent(new g.PopStateEvent('popstate', { state: past[here].state }));
        if (old.hash !== pageURL.hash) g.dispatchEvent(new g.Event('hashchange'));
      });
    },
    back() { this.go(-1); },
    forward() { this.go(1); },
  });
  define('navigator', { userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36 scry', appVersion: '5.0', vendor: 'Google Inc.', platform: 'Linux x86_64', language: 'en-US', languages: ['en-US', 'en'], onLine: true, cookieEnabled: true, hardwareConcurrency: 1, maxTouchPoints: 0, doNotTrack: '1', webdriver: false, sendBeacon: () => true, clipboard: { writeText: () => Promise.resolve(), readText: () => Promise.resolve('') }, permissions: { query: () => Promise.resolve({ state: 'denied' }) } });
  define('localStorage', storage(kept.local));
  define('sessionStorage', storage(kept.session));
  define('matchMedia', matchMedia);
  define('screen', { width: 1280, height: 900, availWidth: 1280, availHeight: 900, colorDepth: 24, pixelDepth: 24, orientation: { type: 'landscape-primary', addEventListener() {} } });
  for (const [n, v] of Object.entries({ innerWidth: 1280, innerHeight: 900, outerWidth: 1280, outerHeight: 900, devicePixelRatio: 1, scrollX: 0, scrollY: 0, pageXOffset: 0, pageYOffset: 0, isSecureContext: true, name: '', closed: false, length: 0, opener: null, frameElement: null, visualViewport: null, origin: pageURL.origin })) define(n, v);
  for (const n of ['hashchange', 'popstate', 'load', 'error', 'unhandledrejection', 'resize', 'scroll', 'beforeunload', 'pagehide', 'pageshow', 'message', 'storage']) if (!(`on${n}` in g)) define(`on${n}`, null);
  for (const n of ['scrollTo', 'scroll', 'scrollBy', 'focus', 'blur', 'close', 'print', 'stop']) define(n, () => {});
  // Who asked for a step wants what it does, so a question that it raises is answered with yes.
  define('alert', (text) => { host.note(`alert: ${String(text).slice(0, 500)}`); });
  // Yes only to what a step of the user's led to, and not to what a page asks by itself.
  define('confirm', (text) => { const yes = app && stepping; host.note(`confirm: ${String(text).slice(0, 500)} (${yes ? 'accepted' : 'declined'})`); return yes; });
  define('prompt', () => null);
  define('open', (url) => { if (app && url) go(url); return null; });
  define('performance', { now, timeOrigin: realDateNow(), mark() {}, measure() {}, clearMarks() {}, clearMeasures() {}, getEntriesByType: () => [], getEntriesByName: () => [], getEntries: () => [], timing: { navigationStart: realDateNow() } });
  define('PerformanceObserver', Object.assign(class { observe() {} disconnect() {} takeRecords() { return []; } }, { supportedEntryTypes: [] }));
  const style = () => new Proxy({ getPropertyValue: () => '', getPropertyPriority: () => '', setProperty() {}, removeProperty() {} }, { get: (t, k) => (k in t ? t[k] : '') });
  define('getComputedStyle', style);
  define('getSelection', () => selection);
  define('CSSStyleSheet', class CSSStyleSheet { constructor() { this.cssRules = []; } insertRule() { return 0; } deleteRule() {} replaceSync() {} replace() { return Promise.resolve(this); } });
  define('CSS', { supports: () => false, escape: (s) => String(s).replace(/[^\w-]/g, '\\$&'), registerProperty() {} });
  const observer = (entry) => class {
    constructor(callback) { this.callback = callback; this.live = new Set(); }
    observe(el) { this.live.add(el); tasks.push(() => { if (this.live.has(el)) this.callback([entry(el)], this); }); }
    unobserve(el) { this.live.delete(el); }
    disconnect() { this.live.clear(); }
    takeRecords() { return []; }
  };
  const rect = () => ({ x: 0, y: 0, top: 0, left: 0, right: 1280, bottom: 900, width: 1280, height: 900, toJSON() { return this; } });
  define('ResizeObserver', observer((target) => ({ target, contentRect: rect(), borderBoxSize: [{ inlineSize: 1280, blockSize: 900 }], contentBoxSize: [{ inlineSize: 1280, blockSize: 900 }] })));
  define('IntersectionObserver', observer((target) => ({ target, isIntersecting: true, intersectionRatio: 1, boundingClientRect: rect(), intersectionRect: rect(), rootBounds: rect(), time: now() })));

  // Elements that name a URL give it resolved, as in a browser. linkedom gives the bare attribute.
  const resolved = (name) => ({ configurable: true,
    get() { const v = this.getAttribute(name); if (v === null) return ''; try { return new URL(v, document.baseURI).href; } catch { return v; } },
    set(v) { this.setAttribute(name, v); } });
  for (const [kind, name] of [['HTMLScriptElement', 'src'], ['HTMLLinkElement', 'href'], ['HTMLImageElement', 'src'], ['HTMLIFrameElement', 'src'], ['HTMLAnchorElement', 'href'], ['HTMLAreaElement', 'href']]) {
    if (window[kind]) Object.defineProperty(window[kind].prototype, name, resolved(name));
  }
  for (const part of ['protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin']) {
    Object.defineProperty(window.HTMLAnchorElement.prototype, part, { configurable: true, get() { try { return new URL(this.href, document.baseURI)[part]; } catch { return ''; } } });
  }

  // Nothing is preloaded, and scripts that hear so do not do it by hand.
  if (window.HTMLLinkElement) Object.defineProperty(window.HTMLLinkElement.prototype, 'relList', { configurable: true, get() {
    const has = (name) => (this.getAttribute('rel') || '').split(/\s+/).includes(name);
    return { supports: (name) => ['stylesheet', 'preload', 'modulepreload', 'prefetch', 'preconnect', 'dns-prefetch'].includes(name), contains: has, add: (name) => { if (!has(name)) this.setAttribute('rel', `${this.getAttribute('rel') || ''} ${name}`.trim()); }, remove() {} };
  } });
  // States that no element is in here. The selector engine takes them for mistakes.
  const states = /:(popover-open|modal|open|fullscreen|focus-visible|focus-within|focus|active|hover|user-valid|user-invalid|autofill|-webkit-autofill|picture-in-picture)(?![\w-])/g;
  for (const kind of [document, g.Element.prototype, g.DocumentFragment.prototype]) for (const name of ['querySelector', 'querySelectorAll', 'matches', 'closest']) {
    const find = kind[name];
    if (find) Object.defineProperty(kind, name, { configurable: true, writable: true, value(selector) { return find.call(this, String(selector).replace(states, ':not(*)')); } });
  }

  const proto = g.Element.prototype;
  // A closed shadow tree is closed to scripts, not to who reads the page.
  const attach = proto.attachShadow;
  Object.defineProperty(proto, 'attachShadow', { configurable: true, writable: true, value(init) { const root = attach.call(this, init); shadows.set(this, root); return root; } });
  // Browsers take the position in any case; linkedom only in lower case.
  const insert = proto.insertAdjacentElement;
  Object.defineProperty(proto, 'insertAdjacentElement', { configurable: true, writable: true, value(position, element) { return insert.call(this, String(position).toLowerCase(), element); } });
  const missing = (name, value) => { if (!(name in proto)) Object.defineProperty(proto, name, { configurable: true, writable: true, value }); };
  act.install(window, {
    go: (url) => go(url),
    submit: (request) => { g.__navigate = request; },
    save: (url, name) => {
      const blob = blobs.get(url);
      if (blob) { host.save(name || blob.name || 'download', blob._bin); return; }
      if (url.startsWith('data:')) { host.save(name || 'download', ask('GET', url).bin); return; }
      g.__navigate = { method: 'GET', url, type: '', body: '', save: name || '' };
    },
  });
  missing('getBoundingClientRect', () => ({ x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0 }));
  missing('getClientRects', () => []);
  for (const n of ['scrollIntoView', 'scrollTo', 'scroll', 'scrollBy', 'setPointerCapture', 'releasePointerCapture', 'select', 'setSelectionRange']) missing(n, function () {});
  for (const n of ['showModal', 'show']) missing(n, function () { this.setAttribute('open', ''); });
  missing('close', function (value) { if (!this.hasAttribute('open')) return; this.removeAttribute('open'); this.returnValue = value; act.fire(this, 'close', { bubbles: false }); });
  missing('animate', () => ({ cancel() {}, finish() {}, play() {}, pause() {}, finished: Promise.resolve(), addEventListener() {} }));
  missing('getAnimations', () => []);
  missing('checkVisibility', () => true);
  for (const n of ['offsetWidth', 'offsetHeight', 'clientWidth', 'clientHeight', 'scrollWidth', 'scrollHeight', 'offsetTop', 'offsetLeft', 'scrollTop', 'scrollLeft']) if (!(n in proto)) Object.defineProperty(proto, n, { configurable: true, get: () => 0, set() {} });
};

// The scripts in the order a browser would run them.
const imports = {};
// Where the page's import map sends the module `name`, or null. Its scopes are not looked at.
g.__mapped = (name, base) => {
  const whole = (name, base) => { if (/^\.{0,2}\/|^[\w+.-]+:/.test(name)) try { return new URL(name, base).href; } catch {} return name; };
  const wanted = whole(name, base);
  let best = null;
  for (const from of Object.keys(imports)) {
    const key = whole(from, document.baseURI);
    if ((key === wanted || (key.endsWith('/') && wanted.startsWith(key))) && (!best || key.length > best[0].length)) best = [key, imports[from]];
  }
  return best && typeof best[1] === 'string' ? whole(best[1] + wanted.slice(best[0].length), document.baseURI) : null;
};
g.__scripts = () => {
  const first = [], later = [];
  let inline = 0;
  for (const el of document.querySelectorAll('script')) {
    const type = (el.getAttribute('type') || '').trim().toLowerCase();
    const module = type === 'module';
    if (type === 'importmap') { guarded('import map', () => Object.assign(imports, JSON.parse(el.textContent).imports)); continue; }
    if (!module && type && !/^(text|application)\/(x-)?(java|ecma)script$/.test(type)) continue;
    if (!module && el.hasAttribute('nomodule')) continue;
    const src = el.getAttribute('src');
    const entry = { element: el, module, url: src ? new URL(src, document.baseURI).href : `${pageURL.href.split('#')[0]}#inline-${++inline}`, text: src ? null : el.textContent };
    (module || (src && (el.hasAttribute('defer') || el.hasAttribute('async'))) ? later : first).push(entry);
  }
  g.__list = [...first, ...later];
  return g.__list.map((s) => [s.module, s.url, s.text, !s.module && later.includes(s)]);
};
g.__run = (index) => { const el = g.__list[index].element; currentScript = g.__list[index].module ? null : el; writeAfter = null; };
g.__ran = (index, ok) => {
  currentScript = null; writeAfter = null;
  const el = g.__list[index].element;
  if (el.getAttribute('src')) { const e = new g.Event(ok ? 'load' : 'error'); guarded('script load', () => { if (ok && el.onload) el.onload(e); if (!ok && el.onerror) el.onerror(e); el.dispatchEvent(e); }); }
};

// Elements that page code added to the page: scripts are fetched and run, style sheets just "load".
const runningScripts = [];
function adopt() {
  for (let i = 0; i < made.length; i++) {
    const el = made[i];
    if (!el.isConnected) continue;
    const link = el.localName === 'link';
    const address = el.getAttribute(link ? 'href' : 'src') || (link ? el.href : el.src);
    if (link && !address) continue;
    made.splice(i--, 1);
    const fire = (type) => { const e = new g.Event(type); guarded(`${type} of ${address}`, () => { const own = el[`on${type}`]; if (own) own.call(el, e); el.dispatchEvent(e); }); };
    if (link) { tasks.push(() => fire('load')); continue; }
    // It is fetched when its turn comes. Hearing of it now, Scry can have it by then.
    if (runs(el)) try { host.soon(new URL(address, document.baseURI).href); } catch {}
    network.push(() => run(el, address, fire));
  }
}
const typeOf = (el) => (el.getAttribute('type') || el.type || '').toLowerCase();
const runs = (el) => /^(module)?$|javascript|ecmascript/.test(typeOf(el));
function run(el, address = el.getAttribute('src'), fire = () => {}) {
  if (!runs(el)) return;
  const type = typeOf(el);
  const url = address ? new URL(address, document.baseURI).href : `${pageURL.href}#dynamic`;
  runningScripts.push([type === 'module', url, address ? null : el.textContent, el, (ok) => { if (address) fire(ok ? 'load' : 'error'); }]);
}

// One step of the event loop. Returns false when nothing is left to do.
g.__tick = (virtualLimit) => {
  adopt();
  if (runningScripts.length) return true;
  if (tasks.length) { guarded('task', tasks.shift()); return true; }
  if (network.length) { guarded('network', network.shift()); return true; }
  let best = null, bestId = 0;
  for (const [id, t] of timers) if (!best || t.at < best.at) { best = t; bestId = id; }
  if (!best || best.at > virtualLimit || ++fired > 20000) return false;
  if (best.at > now()) skipped += best.at - now();
  if (best.every && best.runs++ < 20) best.at += best.every; else timers.delete(bestId);
  guarded('timer', () => (typeof best.fn === 'function' ? best.fn(...best.args) : (0, eval)(String(best.fn))));
  return true;
};
g.__nextScript = () => {
  const s = runningScripts.shift();
  if (!s) return null;
  const [module, url, text, element, done] = s;
  currentScript = module ? null : element; writeAfter = null;
  g.__done = (ok) => { currentScript = null; writeAfter = null; done(ok); };
  return [module, url, text];
};

// The DOM as a browser would show it, near enough: without what is marked as not shown. There is no
// CSS here, so what a style sheet hides stays.
const MOST_DEEP = 1000;
const bare = new Set(['script', 'style', 'noscript', 'template', 'link', 'meta', 'svg']);
const empty = new Set(['area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input', 'link', 'meta', 'source', 'track', 'wbr']);
const esc = (s) => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
// A value that is not to be printed.
const secret = (node) => node.getAttribute('type')?.toLowerCase() === 'password' || /password|one-time-code|cc-/i.test(node.getAttribute('autocomplete') || '');
const fieldState = (node, name) => {
  let out = '';
  if (name === 'option') return node.selected ? ' selected' : '';
  for (const key of ['type', 'placeholder', 'autocomplete', 'role', 'aria-hidden']) if (name === 'input' || key === 'placeholder' || key === 'autocomplete') { const v = node.getAttribute(key); if (v !== null) out += ` ${key}="${esc(v)}"`; }
  for (const key of ['required', 'disabled', 'multiple']) if (node.hasAttribute(key)) out += ` ${key}`;
  if (name === 'input') {
    if (node.type === 'checkbox' || node.type === 'radio') { if (node.checked) out += ' checked'; }
    else if (node.type === 'file') return out;
    else if (node.type !== 'hidden' && !secret(node) && node.value) out += ` value="${esc(node.value)}"`;
  }
  return out;
};
g.__serialize = () => {
  // Links start from here, wherever the page's scripts have moved to.
  const out = [`<title>${esc(document.title)}</title><base href="${esc(document.baseURI)}">`];
  // `slotted` is what stands in the slots of the shadow tree that `node` is in.
  const walk = (node, depth, slotted) => {
    if (node.nodeType === 3) { out.push(esc(node.data)); return; }
    if (node.nodeType !== 1) return;
    if (depth > MOST_DEEP) { missed.deep = true; return; }
    const name = node.localName;
    const attribute = (key) => node.getAttribute(key);
    if (bare.has(name) || node.hasAttribute('hidden') || (name === 'dialog' && !node.hasAttribute('open'))) return;
    if (/(^|;)\s*(display\s*:\s*none|visibility\s*:\s*hidden)/i.test(attribute('style') || '') || (app && act.concealed(node))) return;
    if (name === 'canvas') missed.canvas = true;
    // A frame of no size is there for its scripts, not to be read.
    const sized = (key) => !/^\s*[01](px)?\s*$/.test(attribute(key) ?? '');
    if ((name === 'iframe' || name === 'frame') && (attribute('src') || attribute('srcdoc')) && attribute('src') !== 'about:blank' && sized('width') && sized('height')) missed.frame = true;
    let tag = `<${name}`;
    for (const key of ['href', 'id', 'name']) if (node.hasAttribute(key) && (key === 'id' || name === 'a')) tag += ` ${key}="${esc(attribute(key))}"`;
    if (name === 'input' || name === 'textarea' || name === 'select' || name === 'option') tag += fieldState(node, name);
    // Two labels or buttons side by side are not one word.
    const apart = name === 'button' || name === 'label' ? ' ' : '';
    out.push(`${apart}${tag}>`);
    if (empty.has(name)) return;
    if (name === 'textarea') { out.push(`${secret(node) ? '' : esc(node.value)}</textarea>`); return; }
    // With steps to take, who reads must know what can be clicked.
    const button = app && name === 'button' ? `[button${node.disabled ? ', disabled' : ''}: ` : '';
    out.push(button);
    const root = shadows.get(node);
    let kids = root ? root.childNodes : node.childNodes;
    let next = root ? { nodes: node.childNodes, outer: slotted } : slotted;
    if (name === 'slot' && slotted) {
      const own = attribute('name') || '';
      const given = [...slotted.nodes].filter((n) => (n.nodeType === 1 ? n.getAttribute('slot') || '' : '') === own);
      if (given.length) { kids = given; next = slotted.outer; }
    }
    for (const kid of kids) walk(kid, depth + 1, next);
    out.push(`${button ? ']' : ''}</${name}>${apart}`);
  };
  walk(document.body, 0, null);
  return out.join('');
};
// What is missing from that, one bit each. js.rs has the words for them.
g.__missed = () => [missed.live, missed.worker, missed.canvas, missed.frame, missed.deep, missed.headers].reduce((bits, on, at) => bits | (on ? 1 << at : 0), 0);
g.__goes = () => (g.__navigate ? g.__navigate.url : '');
// Where the page is to go, once: [method, url, Content-Type, body, the name to save it under].
g.__nav = () => {
  const n = g.__navigate;
  g.__navigate = null;
  return n ? [n.method, n.url, n.type, n.body, n.save === undefined ? null : n.save] : null;
};
g.__step = (kind, target, value, name, mime) => { stepping = true; return act.step(kind, target, value, name, mime); };
// Also says why a form was not sent, which may be known only now.
g.__stepped = () => { stepping = false; return act.why(); };
g.__has = (text) => act.has(text);
// The address that the page shows, which a script can change without loading another.
g.__at = () => pageURL.href;
g.__until = (millis) => { fired = 0; return now() + millis; };
g.__storage = () => JSON.stringify({ local: localStorage._all(), session: sessionStorage._all() });
// The page as it is now, to be opened in a browser and looked at. Nothing in it runs there.
g.__snapshot = () => {
  const copy = document.documentElement.cloneNode(true);
  const fields = (root) => [...root.querySelectorAll('input, textarea')];
  const now_ = fields(document.documentElement);
  fields(copy).forEach((field, i) => {
    const live = now_[i];
    if (!live) return;
    if (secret(live) || live.type === 'hidden') field.removeAttribute('value');
    else if (field.localName === 'textarea') field.textContent = live.value;
    else if (live.type !== 'file') field.setAttribute('value', live.value);
    if (live.type === 'checkbox' || live.type === 'radio') field.toggleAttribute('checked', live.checked);
  });
  for (const e of [...copy.querySelectorAll('script, noscript, base, meta[http-equiv]')]) e.remove();
  const head = `<meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="script-src 'none'; object-src 'none'"><base href="${esc(document.baseURI)}">`;
  const html = copy.outerHTML;
  return `<!doctype html>\n${/<head[^>]*>/i.test(html) ? html.replace(/<head[^>]*>/i, (h) => h + head) : head + html}`;
};
