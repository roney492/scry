// What a browser does when someone uses a page, which linkedom leaves out: the state of form fields, what
// a click or Enter does, how a form is sent; and the steps of --do, which act on the page as a person would.

const g = globalThis;

// ---- bytes ----------------------------------------------------------------------------------------
// Bytes cross to Scry, and lie in blobs, as strings with one character for each byte.
export const latin1 = (bytes) => {
  let out = '';
  for (let i = 0; i < bytes.length; i += 8192) out += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192));
  return out;
};
export const toBin = (text) => latin1(new g.TextEncoder().encode(text));
export const bytesOf = (bin) => Uint8Array.from(bin, (c) => c.charCodeAt(0));
export const fromBin = (bin) => new g.TextDecoder().decode(bytesOf(bin));

// ---- events ---------------------------------------------------------------------------------------
// As in browsers, a listener that throws is reported, and what the event does still happens.
const threw = (type, e) => g.__host.error(`${type} handler: ${e && (e.message || e)}`);
const mouse = { button: 0, buttons: 0, detail: 1, altKey: false, ctrlKey: false, metaKey: false, shiftKey: false, clientX: 0, clientY: 0 };
export function fire(element, type, init = {}) {
  const event = new g.Event(type, { bubbles: true, cancelable: true, composed: true, ...init });
  for (const [key, value] of Object.entries(init)) if (event[key] === undefined) try { event[key] = value; } catch {}
  try { element.dispatchEvent(event); } catch (e) { threw(type, e); }
  return event;
}

// ---- where things are -----------------------------------------------------------------------------
const all = (selector, root = g.document) => [...root.querySelectorAll(selector)];
const formOf = (element) => {
  const id = element.getAttribute('form');
  return id ? g.document.getElementById(id) : element.closest('form');
};
const controls = (form) => all('input, select, textarea, button').filter((c) => formOf(c) === form);

let focused = null;
export function focus(element) {
  if (focused === element) return;
  blur();
  focused = element;
  fire(element, 'focus', { bubbles: false });
  fire(element, 'focusin');
}
export function blur() {
  const old = focused;
  focused = null;
  if (!old) return;
  fire(old, 'blur', { bubbles: false });
  fire(old, 'focusout');
}

// ---- the state of fields --------------------------------------------------------------------------
const typed = new WeakMap(); // the value of a field, once a script or a step has set one
const chosen = new WeakMap(); // the files of a file field
const TYPES = /^(button|checkbox|color|date|datetime-local|email|file|hidden|image|month|number|password|radio|range|reset|search|submit|tel|text|time|url|week)$/;

// `submit` is how a form is sent: { method, url, type, body }. `save` keeps a file that the page hands out.
let browser = null;

const property = (kind, name, get, set) => {
  if (kind) Object.defineProperty(kind.prototype, name, { configurable: true, get, set: set || (() => {}) });
};
const flag = (kind, name, attribute = name.toLowerCase()) =>
  property(kind, name, function () { return this.hasAttribute(attribute); }, function (on) { this.toggleAttribute(attribute, !!on); });

const optionValue = (option) => option.getAttribute('value') ?? option.textContent.replace(/\s+/g, ' ').trim();
const selected = (select) => {
  const options = all('option', select);
  const marked = options.filter((o) => o.hasAttribute('selected'));
  if (select.hasAttribute('multiple')) return marked;
  return options.length ? [marked[0] || options[0]] : [];
};
const choose = (select, wanted) => {
  for (const option of all('option', select)) option.toggleAttribute('selected', option === wanted);
};

// Whether a box is ticked is not its `checked` attribute, which React writes again as it was at first.
const ticked = new WeakMap();
const isChecked = (input) => ticked.get(input) ?? input.hasAttribute('checked');
const check = (input, on) => {
  ticked.set(input, on);
  const name = input.getAttribute('name');
  if (!on || input.type !== 'radio' || !name) return;
  for (const other of all('input')) if (other !== input && other.type === 'radio' && other.getAttribute('name') === name && formOf(other) === formOf(input)) ticked.set(other, false);
};

const off = (c) => c.disabled || !!c.closest('fieldset[disabled]');

const missingValue = (c) => {
  if (!c.hasAttribute('required') || off(c)) return false;
  if (c.localName === 'input' && c.type === 'checkbox') return !isChecked(c);
  if (c.localName === 'input' && c.type === 'radio') return !all('input', formOf(c) || g.document).some((o) => o.type === 'radio' && o.getAttribute('name') === c.getAttribute('name') && isChecked(o));
  if (c.localName === 'input' && c.type === 'file') return !(chosen.get(c) || []).length;
  return c.value === '';
};
const invalid = (c) => {
  if (c.localName === 'button' || off(c)) return '';
  if (missingValue(c)) return 'is required';
  const value = c.localName === 'input' ? c.value : '';
  if (!value) return '';
  if (c.type === 'email' && !/^[^\s@]+@[^\s@]+$/.test(value)) return 'is not an email address';
  const pattern = c.getAttribute('pattern');
  if (pattern) try { if (!new RegExp(`^(?:${pattern})$`, 'v').test(value)) return 'does not have the asked pattern'; } catch {}
  if (c.type === 'number' || c.type === 'range') {
    const [number, min, max] = [+value, c.getAttribute('min'), c.getAttribute('max')];
    if (Number.isNaN(number)) return 'is not a number';
    if (min !== null && number < +min) return `is less than ${min}`;
    if (max !== null && number > +max) return `is more than ${max}`;
    // As in browsers, a number with no step is a whole one, counted from the least or the first value.
    const step = c.getAttribute('step') ?? '1';
    if (c.type === 'number' && step !== 'any' && +step > 0) {
      const off = (number - +(min ?? c.getAttribute('value') ?? 0)) / +step;
      if (Math.abs(off - Math.round(off)) > Math.max(1e-7, Math.abs(off) * 1e-12)) return `is not in steps of ${step}`;
    }
  }
  return '';
};

// ---- sending a form -------------------------------------------------------------------------------
export function entries(form, submitter) {
  const out = [];
  for (const c of controls(form)) {
    const name = c.getAttribute('name');
    const type = c.localName === 'button' ? c.type : c.localName === 'input' ? c.type : '';
    if (off(c)) continue;
    if (type === 'image' && c === submitter) { out.push([name ? `${name}.x` : 'x', '0'], [name ? `${name}.y` : 'y', '0']); continue; }
    if (!name) continue;
    if (c.localName === 'select') for (const o of selected(c)) out.push([name, optionValue(o)]);
    else if (type === 'checkbox' || type === 'radio') { if (isChecked(c)) out.push([name, c.value]); }
    else if (type === 'file') for (const f of chosen.get(c)?.length ? chosen.get(c) : [new g.File([], '', { type: 'application/octet-stream' })]) out.push([name, f]);
    else if (c.localName === 'button' || /^(submit|button|reset|image)$/.test(type)) { if (c === submitter) out.push([name, c.value]); }
    else out.push([name, c.value]);
  }
  return out;
}

export function multipart(list) {
  const boundary = `----scry${[...g.crypto.getRandomValues(new Uint8Array(12))].map((b) => b.toString(16).padStart(2, '0')).join('')}`;
  const safe = (s) => toBin(String(s).replace(/\r/g, '%0D').replace(/\n/g, '%0A').replace(/"/g, '%22'));
  let body = '';
  for (const [name, value] of list) {
    body += `--${boundary}\r\nContent-Disposition: form-data; name="${safe(name)}"`;
    if (value instanceof g.Blob) body += `; filename="${safe(value.name ?? 'blob')}"\r\nContent-Type: ${safe(value.type || 'application/octet-stream')}\r\n\r\n${value._bin}\r\n`;
    else body += `\r\n\r\n${toBin(String(value))}\r\n`;
  }
  return [`${body}--${boundary}--\r\n`, `multipart/form-data; boundary=${boundary}`];
}

/** What a request's body is as bytes, and the Content-Type that it then has. */
export function encodeBody(body) {
  if (body === undefined || body === null) return ['', null];
  if (typeof body === 'string') return [toBin(body), 'text/plain;charset=UTF-8'];
  if (body instanceof g.URLSearchParams) return [toBin(body.toString()), 'application/x-www-form-urlencoded;charset=UTF-8'];
  if (body instanceof g.FormData) return multipart(body._l);
  if (body instanceof g.Blob) return [body._bin, body.type || null];
  if (body instanceof ArrayBuffer) return [latin1(new Uint8Array(body)), null];
  if (ArrayBuffer.isView(body)) return [latin1(new Uint8Array(body.buffer, body.byteOffset, body.byteLength)), null];
  return [toBin(String(body)), 'text/plain;charset=UTF-8'];
}

function send(form, submitter) {
  const given = (name) => submitter?.getAttribute(`form${name}`) ?? form.getAttribute(name);
  const method = (given('method') || 'get').toLowerCase();
  if (method === 'dialog') { form.closest('dialog')?.removeAttribute('open'); return; }
  const url = new g.URL(given('action') || g.location.href, g.document.baseURI);
  const list = entries(form, submitter);
  const plain = () => new g.URLSearchParams(list.map(([k, v]) => [k, v instanceof g.Blob ? v.name : v])).toString();
  if (method !== 'post') {
    // An address is written into logs and histories.
    if (controls(form).some((c) => c.localName === 'input' && c.type === 'password' && c.value)) { blocked = 'the form was not sent, as it would put a password in the address'; return; }
    url.search = plain();
    browser.submit({ method: 'GET', url: url.href, type: '', body: '' });
    return;
  }
  const enctype = (given('enctype') || '').toLowerCase();
  const [body, type] = enctype === 'multipart/form-data' ? multipart(list)
    : [toBin(plain()), enctype === 'text/plain' ? 'text/plain' : 'application/x-www-form-urlencoded'];
  browser.submit({ method: 'POST', url: url.href, type, body });
}

/** Why a form that was to be sent was not, or nothing. */
let blocked = '';
const faults = (fields) => fields.map((c) => [c, invalid(c)]).filter(([, why]) => why);
const told = (wrong) => wrong.map(([c, why]) => `"${nameOf(c)}" ${why}`).join(', ');
// A script that asks for the fields to be shown as wrong sends nothing, and a person would see why.
const showFaults = (fields) => {
  const wrong = faults(fields);
  for (const [c] of wrong) fire(c, 'invalid', { bubbles: false });
  if (wrong.length) blocked = `the page says that the form is not complete: ${told(wrong)}`;
  return !wrong.length;
};
// A step's own click: what it does then waits for the jobs that its listeners queued, as in a browser,
// where React has redrawn by the time the form is sent.
let byStep = false;
function requestSubmit(form, submitter, later) {
  if (!form.hasAttribute('novalidate') && !submitter?.hasAttribute('formnovalidate')) {
    const wrong = faults(controls(form));
    if (wrong.length) {
      for (const [c] of wrong) fire(c, 'invalid', { bubbles: false });
      blocked = `the form was not sent: ${told(wrong)}`;
      return;
    }
  }
  const go = () => { if (form.isConnected && !fire(form, 'submit', { submitter }).defaultPrevented) send(form, submitter); };
  if (later) g.queueMicrotask(go); else go();
}

// ---- handlers written into the HTML ---------------------------------------------------------------
// A form's fields are its properties by their names, as old pages use them: form.user.value.
export function named(form) {
  for (const c of controls(form)) {
    const name = c.getAttribute('name');
    if (name && !(name in form)) Object.defineProperty(form, name, { configurable: true, get: () => c });
  }
  return form;
}

// onclick="save()" and its like, which linkedom keeps as text only. Each is compiled when its event first
// reaches it, and again if it was changed, with the element, its form and the document in scope.
const wired = new WeakMap();
function wire(target, type, bubbles) {
  const attribute = `on${type}`;
  for (let e = target; e && e.nodeType === 1; e = bubbles ? e.parentNode : null) {
    const code = e.getAttribute(attribute);
    const old = wired.get(e)?.get(type);
    if (code === null ? !old : old?.code === code) continue;
    if (old) e.removeEventListener(type, old.run);
    wired.get(e)?.delete(type);
    if (code === null) continue;
    const form = e.localName === 'form' ? e : formOf(e);
    if (form) named(form);
    try {
      const body = new g.Function('event', `with (this.ownerDocument) with (this.form || {}) with (this) {\n${code}\n}`);
      const run = function (event) {
        try { if (body.call(this, event) === false) event.preventDefault(); } catch (error) { threw(type, error); }
      };
      e.addEventListener(type, run);
      if (!wired.has(e)) wired.set(e, new Map());
      wired.get(e).set(type, { code, run });
    } catch (error) { threw(type, error); }
  }
}

// ---- what a click does ----------------------------------------------------------------------------
function follow(link) {
  const href = link.getAttribute('href').trim();
  if (/^javascript:/i.test(href)) {
    const code = decodeURIComponent(href.slice(11));
    if (!/^\s*(void\s*\(?\s*0?\s*\)?)?\s*;?\s*$/.test(code)) try { (0, eval)(code); } catch (e) { g.__host.error(`javascript: link: ${e.message || e}`); }
    return;
  }
  const url = new g.URL(href, g.document.baseURI).href;
  if (link.hasAttribute('download') || /^(blob|data):/.test(url)) { browser.save(url, link.getAttribute('download') || ''); return; }
  if (!/^(mailto|tel|sms):/.test(url)) browser.go(url);
}

// What a click on `target` does besides calling its listeners, as the browser's "activation behaviour".
function activation(target) {
  for (let e = target; e && e.nodeType === 1; e = e.parentNode) {
    const name = e.localName;
    const type = name === 'input' || name === 'button' ? e.type : '';
    if ((name === 'a' || name === 'area') && e.hasAttribute('href')) return { run: () => follow(e) };
    if (name === 'button' || (name === 'input' && /^(submit|image|reset|button)$/.test(type))) {
      const form = !e.disabled && formOf(e);
      if (!form) return null;
      if (type === 'submit' || type === 'image') return { run: (later) => requestSubmit(form, e, later) };
      return type === 'reset' ? { run: () => form.reset() } : null;
    }
    if (name === 'input' && (type === 'checkbox' || type === 'radio')) {
      if (e.disabled) return null;
      // The box changes before its listeners hear of the click, and changes back if one says no.
      const before = [...all('input'), e].filter((o) => o === e || (type === 'radio' && o.getAttribute('name') === e.getAttribute('name'))).map((o) => [o, isChecked(o)]);
      const was = isChecked(e);
      check(e, type === 'radio' || !was);
      return {
        undo: () => { for (const [o, on] of before) ticked.set(o, on); },
        run: () => { if (was !== isChecked(e)) { fire(e, 'input', { cancelable: false }); fire(e, 'change', { cancelable: false }); } },
      };
    }
    if (name === 'summary' && e.parentNode?.localName === 'details') return { run: () => { e.parentNode.toggleAttribute('open'); fire(e.parentNode, 'toggle', { bubbles: false }); } };
    if (name === 'label') {
      const id = e.getAttribute('for');
      const control = id ? g.document.getElementById(id) : e.querySelector('input, select, textarea, button');
      if (!control || control === target || control.contains(target)) return null;
      return { run: () => { focus(control); control.click(); } };
    }
  }
  return null;
}

// ---- making linkedom's elements behave ------------------------------------------------------------
export function install(window, hooks) {
  browser = hooks;
  const { HTMLInputElement: Input, HTMLTextAreaElement: Area, HTMLSelectElement: Select, HTMLOptionElement: Option, HTMLButtonElement: Button, HTMLFormElement: Form, HTMLLabelElement: Label } = window;
  property(Input, 'type', function () { const t = (this.getAttribute('type') || '').toLowerCase(); return TYPES.test(t) ? t : 'text'; }, function (v) { this.setAttribute('type', v); });
  property(Button, 'type', function () { const t = (this.getAttribute('type') || '').toLowerCase(); return t === 'button' || t === 'reset' ? t : 'submit'; }, function (v) { this.setAttribute('type', v); });
  property(Area, 'type', () => 'textarea');
  property(Select, 'type', function () { return this.hasAttribute('multiple') ? 'select-multiple' : 'select-one'; });
  property(Input, 'value', function () {
    if (this.type === 'file') return chosen.get(this)?.length ? `C:\\fakepath\\${chosen.get(this)[0].name}` : '';
    return typed.get(this) ?? this.getAttribute('value') ?? (this.type === 'checkbox' || this.type === 'radio' ? 'on' : '');
  }, function (v) { if (this.type !== 'file') typed.set(this, v === null ? '' : String(v)); else if (!v) chosen.delete(this); });
  property(Area, 'value', function () { return typed.get(this) ?? this.textContent; }, function (v) { typed.set(this, v === null ? '' : String(v)); });
  property(Button, 'value', function () { return this.getAttribute('value') ?? ''; }, function (v) { this.setAttribute('value', v); });
  property(Input, 'defaultValue', function () { return this.getAttribute('value') ?? ''; }, function (v) { this.setAttribute('value', v); });
  property(Input, 'checked', function () { return isChecked(this); }, function (v) { check(this, !!v); });
  property(Input, 'defaultChecked', function () { return this.hasAttribute('checked'); }, function (v) { this.toggleAttribute('checked', !!v); });
  property(Input, 'files', function () { return this.type === 'file' ? chosen.get(this) || [] : null; }, function (v) { chosen.set(this, [...v]); });
  property(Input, 'valueAsNumber', function () { return this.value === '' ? NaN : +this.value; }, function (v) { typed.set(this, String(v)); });

  property(Option, 'value', function () { return optionValue(this); }, function (v) { this.setAttribute('value', v); });
  property(Option, 'text', function () { return this.textContent.replace(/\s+/g, ' ').trim(); }, function (v) { this.textContent = v; });
  property(Option, 'label', function () { return this.getAttribute('label') ?? this.textContent.trim(); });
  property(Option, 'selected', function () {
    const select = this.closest('select');
    return select ? selected(select).includes(this) : this.hasAttribute('selected');
  }, function (on) {
    const select = this.closest('select');
    if (on && select && !select.hasAttribute('multiple')) choose(select, this);
    else this.toggleAttribute('selected', !!on);
  });
  flag(Option, 'defaultSelected', 'selected');
  property(Select, 'options', function () { return all('option', this); });
  property(Select, 'length', function () { return all('option', this).length; });
  property(Select, 'selectedOptions', function () { return selected(this); });
  property(Select, 'selectedIndex', function () { return all('option', this).indexOf(selected(this)[0]); }, function (i) { choose(this, all('option', this)[i]); });
  property(Select, 'value', function () { const o = selected(this)[0]; return o ? optionValue(o) : ''; }, function (v) { choose(this, all('option', this).find((o) => optionValue(o) === String(v))); });

  for (const kind of [Input, Area, Select, Button]) {
    if (!kind) continue;
    for (const name of ['disabled', 'required', 'readOnly', 'multiple', 'autofocus']) flag(kind, name);
    property(kind, 'form', function () { return formOf(this); });
    property(kind, 'labels', function () { return all('label').filter((l) => l.contains(this) || (this.id && l.getAttribute('for') === this.id)); });
    property(kind, 'name', function () { return this.getAttribute('name') ?? ''; }, function (v) { this.setAttribute('name', v); });
    property(kind, 'validationMessage', function () { return invalid(this); });
    property(kind, 'validity', function () { return { valid: !invalid(this), valueMissing: missingValue(this), customError: false }; });
    kind.prototype.checkValidity = function () { const ok = !invalid(this); if (!ok) fire(this, 'invalid', { bubbles: false }); return ok; };
    kind.prototype.reportValidity = function () { return showFaults([this]); };
    kind.prototype.setCustomValidity = () => {};
  }
  property(Label, 'htmlFor', function () { return this.getAttribute('for') ?? ''; }, function (v) { this.setAttribute('for', v); });
  property(Label, 'control', function () { return this.htmlFor ? g.document.getElementById(this.htmlFor) : this.querySelector('input, select, textarea, button'); });

  if (Form) {
    property(Form, 'elements', function () {
      const list = controls(this);
      for (const c of list) for (const key of [c.getAttribute('name'), c.id]) if (key && !(key in list)) list[key] = c;
      list.namedItem = (key) => list[key] || null;
      return list;
    });
    property(Form, 'method', function () { return (this.getAttribute('method') || 'get').toLowerCase(); }, function (v) { this.setAttribute('method', v); });
    property(Form, 'action', function () { return new g.URL(this.getAttribute('action') || g.location.href, g.document.baseURI).href; }, function (v) { this.setAttribute('action', v); });
    flag(Form, 'noValidate');
    Form.prototype.submit = function () { send(this); };
    Form.prototype.requestSubmit = function (submitter) { requestSubmit(this, submitter); };
    Form.prototype.checkValidity = function () { return controls(this).every((c) => !invalid(c)); };
    Form.prototype.reportValidity = function () { return showFaults(controls(this)); };
    Form.prototype.reset = function () {
      if (fire(this, 'reset').defaultPrevented) return;
      for (const c of controls(this)) { typed.delete(c); chosen.delete(c); ticked.delete(c); }
    };
  }
  Object.defineProperty(g.document, 'forms', { configurable: true, get: () => {
    const forms = all('form').map(named);
    for (const form of forms) for (const key of [form.getAttribute('name'), form.id]) if (key && !(key in forms)) forms[key] = form;
    return forms;
  } });
  Object.defineProperty(g.document, 'activeElement', { configurable: true, get: () => (focused && focused.isConnected ? focused : g.document.body) });

  const element = g.Element.prototype;
  const dispatch = element.dispatchEvent;
  Object.defineProperty(element, 'dispatchEvent', { configurable: true, writable: true, value(event) {
    wire(this, event.type, event.bubbles);
    const act = event.type === 'click' ? activation(this) : null;
    const later = act && byStep;
    if (event.type === 'click') byStep = false;
    let result = true;
    try { result = dispatch.call(this, event); } catch (e) { threw(event.type, e); }
    if (act) { if (event.defaultPrevented) act.undo?.(); else act.run(later); }
    return result;
  } });
  // linkedom has methods of these names on HTMLElement too, which would stand before these.
  const method = (name, value) => { for (const proto of [element, window.HTMLElement.prototype]) Object.defineProperty(proto, name, { configurable: true, writable: true, value }); };
  method('click', function () { if (!this.disabled) fire(this, 'click', mouse); });
  method('focus', function () { focus(this); });
  method('blur', function () { if (focused === this) blur(); });
}

// ---- finding what a step is about -----------------------------------------------------------------
const clean = (text) => String(text ?? '').replace(/\s+/g, ' ').trim();
const norm = (text) => clean(text).toLowerCase().replace(/\s*[:*]+$/, '');

// ponytail: there is no CSS here. Beyond what the page itself marks as hidden, only the two usual class
// names for it count, and only with no class beside them that shows the element again on a wide screen.
export function concealed(element) {
  if (element.hasAttribute('hidden') || (element.localName === 'dialog' && !element.hasAttribute('open'))) return true;
  if (/(^|;)\s*(display\s*:\s*none|visibility\s*:\s*hidden)/i.test(element.getAttribute('style') || '')) return true;
  const classes = element.getAttribute('class');
  if (!classes) return false;
  const names = classes.split(/\s+/);
  if (names.includes('modal') && names.includes('fade') && !names.includes('show') && !names.includes('in')) return true;
  return (names.includes('d-none') && !names.some((n) => /^d-(sm|md|lg|xl|xxl)-(?!none)/.test(n)))
    || (names.includes('hidden') && !names.some((n) => /^(sm|md|lg|xl|2xl):(block|flex|inline|inline-block|inline-flex|grid|table|table-cell|contents)$/.test(n)));
}
const visible = (element) => {
  for (let e = element; e && e.nodeType === 1; e = e.parentNode) if (e.localName === 'template' || concealed(e)) return false;
  return true;
};
// The text of an element with its parts kept apart, as they are on a screen: <td>INV-7</td><td>Paid</td>
// is two words.
const words = (node, skip) => {
  if (node.nodeType === 3) return node.data;
  if (node.nodeType !== 1 || /^(script|style|template|noscript)$/.test(node.localName) || skip?.(node)) return '';
  const inner = [...node.childNodes].map((kid) => words(kid, skip)).join('');
  return /^(b|i|em|strong|mark|u)$/.test(node.localName) ? inner : ` ${inner} `;
};

const withoutFields = (node) => (node.nodeType === 3 ? node.data : node.nodeType !== 1 || /^(input|select|textarea|button|option)$/.test(node.localName) ? '' : [...node.childNodes].map(withoutFields).join(''));
const labelledBy = (e) => (e.getAttribute('aria-labelledby') || '').split(/\s+/).map((id) => (id && g.document.getElementById(id)?.textContent) || '').join(' ');
function fieldNames(e) {
  const out = [];
  if (e.id) for (const l of all('label')) if (l.getAttribute('for') === e.id) out.push(withoutFields(l));
  const wrapping = e.closest('label');
  if (wrapping) out.push(withoutFields(wrapping));
  out.push(e.getAttribute('aria-label'), labelledBy(e), e.getAttribute('placeholder'), e.getAttribute('name'), e.id, e.getAttribute('title'), e.getAttribute('data-testid'), e.getAttribute('autocomplete'));
  // A field with no label of its own has most often its name just before it, or in the cell before it.
  const before = e.previousElementSibling || e.closest('td')?.previousElementSibling || (e.parentNode?.children.length === 1 && e.parentNode.previousElementSibling);
  if (before && clean(before.textContent).length < 60 && !before.querySelector('input, select, textarea')) out.push(before.textContent);
  return out;
}
const clickNames = (e) => [e.textContent, e.getAttribute('aria-label'), labelledBy(e), e.localName === 'input' ? e.getAttribute('value') : '', e.getAttribute('title'), e.querySelector('img[alt]')?.getAttribute('alt'), e.getAttribute('name'), e.id, e.getAttribute('data-testid')];
const nameOf = (e) => clean([...(/^(input|select|textarea)$/.test(e.localName) && !/^(submit|button|reset)$/.test(e.type) ? fieldNames(e) : clickNames(e))].find((n) => clean(n)) || e.localName).slice(0, 60);

const FIELDS = 'input:not([type=hidden]), textarea, select, [contenteditable]:not([contenteditable=false]), [role=textbox]';
const CLICKABLE = 'a, button, input[type=submit], input[type=button], input[type=reset], input[type=image], input[type=checkbox], input[type=radio], summary, label, [role=button], [role=link], [role=menuitem], [role=tab], [role=option], [role=checkbox], [role=radio], [role=switch], [onclick]';
const CSS = /^([#.[]|[a-z][a-z0-9]*([#.[:]|\s*>))/;

// The best match for `target` under `root`: one whose name is it, else starts with it, else holds it.
function best(root, target, selector, names, nth, mayHide) {
  const candidates = [...(root.nodeType === 1 && root.matches(selector) ? [root] : []), ...all(selector, root)].filter((e) => mayHide?.(e) || visible(e));
  if (CSS.test(target)) {
    try { const found = all(target, root).filter(visible); if (found.length) return found[(nth || 1) - 1]; } catch {}
  }
  const want = norm(target);
  const ranked = [[], [], []];
  for (const e of candidates) {
    const has = names(e).map(norm).filter(Boolean);
    const rank = has.includes(want) ? 0 : has.some((n) => n.startsWith(want)) ? 1 : has.some((n) => n.includes(want)) ? 2 : -1;
    if (rank >= 0) ranked[rank].push(e);
  }
  const first = ranked.find((r) => r.length);
  // Of two with one name, the one in the form that is being filled in.
  const form = !nth && first?.length > 1 && focused?.isConnected ? formOf(focused) : null;
  return (form && first.find((e) => formOf(e) === form)) || first?.[(nth || 1) - 1];
}

// "Delete[2]" is the second one, and "INV-7 >> Delete" the one nearest to where it says "INV-7".
// One record of many: a step does not look past it for what to act on.
const RECORD = 'tr, li, [role=row], [role=listitem], article';
const shape = (e) => `${e.localName}.${(e.getAttribute('class') || '').split(/\s+/)[0]}>${e.firstElementChild.localName}`;
// One of several alike beside each other, as the cards of a list are.
const oneOfMany = (e) => !!e.firstElementChild && [...(e.parentNode?.children || [])].some((o) => o !== e && o.firstElementChild && shape(o) === shape(e));

function locate(target, selector, names, mayHide) {
  let near = null;
  const at = target.indexOf(' >> ');
  if (at > 0) [near, target] = [target.slice(0, at), target.slice(at + 4)];
  let nth;
  const numbered = /^(.*?)\s*\[(\d+)\]$/.exec(target);
  if (numbered && numbered[1]) [target, nth] = [numbered[1], +numbered[2]];
  const body = g.document.body;
  if (near === null) {
    // What an open dialog holds comes before the page behind it.
    const front = all('dialog[open], [aria-modal=true], [role=dialog][data-state=open]').filter(visible).pop();
    const found = (front && best(front, target, selector, names, nth, mayHide)) || best(body, target, selector, names, nth, mayHide);
    if (found || selector !== CLICKABLE) return found;
    // Anything at all that says just this, as frameworks put click handlers on any element.
    return all('*', body).filter((e) => norm(e.textContent) === norm(target) && visible(e) && ![...e.children].some((c) => norm(c.textContent) === norm(target)))[(nth || 1) - 1];
  }
  // As a word of its own: "INV-7" is not in "INV-71", nor in "INV-7-2".
  const word = '\\p{L}\\p{N}_';
  const escaped = norm(near).replace(/[\\^$.*+?()[\]{}|]/g, '\\$&');
  const whole = new RegExp(`(?:^|[^${word}./-]|(?:^|[^${word}])[./-])${escaped}(?![${word}]|[./-][${word}])`, 'u');
  const holds = (e) => whole.test(norm(words(e)));
  let places = all('*', body).filter((e) => holds(e) && visible(e) && ![...e.children].some(holds));
  // A heading or a search box may repeat what a record says; the record is what is meant.
  if (places.some((e) => e.closest(RECORD))) places = places.filter((e) => e.closest(RECORD));
  for (let e of places) {
    const from = e;
    for (; e && e !== body.parentNode; e = e.parentNode) {
      const found = best(e, target, selector, names, nth, mayHide);
      const record = found?.closest(RECORD);
      // Never one that belongs to another record.
      if (found && (!record || record.contains(from) || holds(record))) return found;
      if (found || e.matches(RECORD) || oneOfMany(e)) break;
    }
  }
  return undefined;
}

/** What a box to type in is called, for who reads the page. */
export const boxName = (e) => clean(fieldNames(e).find((n) => clean(n)) || '').slice(0, 60);

const listed = (selector) => [...new Set(all(selector).filter(visible).map(nameOf))].slice(0, 25).map((n) => `"${n}"`).join(', ') || 'none';

// ---- the steps ------------------------------------------------------------------------------------
const key = (element, type, name) => fire(element, type, { key: name, code: name.length === 1 ? `Key${name.toUpperCase()}` : name, keyCode: name === 'Enter' ? 13 : name === 'Escape' ? 27 : name === 'Tab' ? 9 : name.length === 1 ? name.toUpperCase().charCodeAt(0) : 0, which: name === 'Enter' ? 13 : 0, ...mouse, detail: 0 });

const setNative = (element, value) => {
  // The prototype's own setter, not one that a framework put on the element to notice its scripts' writes.
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(element), 'value').set.call(element, value);
};

function type(element, value) {
  focus(element);
  key(element, 'keydown', value.slice(-1) || 'Delete');
  fire(element, 'beforeinput', { inputType: 'insertText', data: value });
  setNative(element, value);
  fire(element, 'input', { inputType: 'insertText', data: value, cancelable: false });
  key(element, 'keyup', value.slice(-1) || 'Delete');
  fire(element, 'change', { cancelable: false });
}

const isOn = (value) => !/^(|off|false|no|0|unchecked)$/i.test(value.trim());

function fill(target, value) {
  let field = locate(target, FIELDS, fieldNames);
  if (!field) return `no field says "${target}". Fields: ${listed(FIELDS)}`;
  if (off(field) || field.hasAttribute('readonly')) return `"${nameOf(field)}" is ${off(field) ? 'disabled' : 'read-only'}`;
  if (field.localName === 'select') {
    const options = all('option', field);
    const want = norm(value);
    const option = options.find((o) => norm(o.textContent) === want || norm(optionValue(o)) === want) || options.find((o) => norm(o.textContent).includes(want));
    if (!option) return `"${nameOf(field)}" has no such option. Options: ${options.slice(0, 25).map((o) => `"${clean(o.textContent)}"`).join(', ')}`;
    focus(field);
    option.selected = true;
    fire(field, 'input', { cancelable: false });
    fire(field, 'change', { cancelable: false });
    return '';
  }
  if (field.localName === 'input' && (field.type === 'checkbox' || field.type === 'radio')) {
    // "Plan=Gold" names a group of radio buttons and the one to pick.
    if (field.type === 'radio' && !/^(on|off|true|false|yes|no|1|0)$/i.test(value)) {
      const one = all('input').find((o) => o.type === 'radio' && o.getAttribute('name') === field.getAttribute('name') && [...fieldNames(o), o.value].some((n) => norm(n) === norm(value)));
      if (!one) return `"${nameOf(field)}" has no choice "${value}"`;
      field = one;
    }
    if (field.checked !== isOn(value) || field.type === 'radio') field.click();
    return '';
  }
  if (field.localName === 'input' && field.type === 'file') return `"${nameOf(field)}" takes a file: use upload`;
  if (field.localName !== 'input' && field.localName !== 'textarea') {
    focus(field);
    fire(field, 'beforeinput', { inputType: 'insertText', data: value });
    field.textContent = value;
    fire(field, 'input', { inputType: 'insertText', data: value, cancelable: false });
    return '';
  }
  // A one-time code often has a box for each character.
  const most = +field.getAttribute('maxlength') || 0;
  if (most === 1 && value.length > 1) {
    const boxes = all('input').filter((b) => b.getAttribute('maxlength') === '1' && visible(b));
    const first = boxes.indexOf(field);
    if (boxes.length - first < value.length) return `there are fewer boxes than characters`;
    [...value].forEach((character, i) => type(boxes[first + i], character));
    return '';
  }
  type(field, most > 0 ? value.slice(0, most) : value);
  return most > 0 && value.length > most ? `the field takes only ${most} characters` : '';
}

function click(target) {
  const element = locate(target, CLICKABLE, clickNames);
  if (!element) return `nothing to click says "${target}". Clickable: ${listed(CLICKABLE)}`;
  if (element.disabled || element.closest('fieldset[disabled]') || element.getAttribute('aria-disabled') === 'true') return `"${nameOf(element)}" is disabled`;
  fire(element, 'pointerdown', mouse);
  const down = fire(element, 'mousedown', mouse);
  if (!down.defaultPrevented) focus(element);
  fire(element, 'pointerup', mouse);
  fire(element, 'mouseup', mouse);
  byStep = true;
  element.click();
  byStep = false;
  return '';
}

function press(name) {
  const element = focused && focused.isConnected ? focused : g.document.body;
  const down = key(element, 'keydown', name);
  if (name === 'Enter' && !down.defaultPrevented) {
    key(element, 'keypress', name);
    const form = element.localName === 'input' && formOf(element);
    if (form) {
      const button = controls(form).find((c) => (c.localName === 'button' || c.localName === 'input') && (c.type === 'submit' || c.type === 'image'));
      if (button) { byStep = true; button.click(); byStep = false; } else requestSubmit(form, undefined, true);
    } else if (element.localName === 'button' || element.localName === 'a') element.click();
  }
  key(element, 'keyup', name);
  return '';
}

function upload(target, name, mime, bin) {
  const isFile = (e) => e.localName === 'input' && e.type === 'file';
  // A file field is often hidden behind a button or a label of its own.
  let field = locate(target, 'input[type=file]', fieldNames, isFile);
  if (!field) {
    const near = locate(target, CLICKABLE, clickNames);
    const inside = near && (near.control || near.querySelector?.('input[type=file]') || near.parentNode?.querySelector('input[type=file]'));
    field = inside && isFile(inside) ? inside : all('input').filter(isFile).length === 1 ? all('input').find(isFile) : null;
  }
  if (!field) return `no file field says "${target}"`;
  if (field.disabled) return `"${nameOf(field)}" is disabled`;
  const file = new g.File([], name, { type: mime });
  file._bin = bin;
  chosen.set(field, field.hasAttribute('multiple') ? [...(chosen.get(field) || []), file] : [file]);
  fire(field, 'input', { cancelable: false });
  fire(field, 'change', { cancelable: false });
  return '';
}

/** One step of --do. Gives nothing if it was done, and what was wrong if not. */
export function step(kind, target, value, name, mime) {
  blocked = '';
  try {
    const wrong = kind === 'click' ? click(target)
      : kind === 'fill' ? fill(target, value)
      : kind === 'press' ? press(target)
      : kind === 'upload' ? upload(target, name, mime, value)
      : kind === 'open' ? (/^(https?:|\/|\.{0,2}\/|\?|#)/.test(target) ? (browser.go(new g.URL(target, g.document.baseURI).href), '') : click(target))
      : `there is no step "${kind}"`;
    return wrong || blocked;
  } catch (e) {
    return `it failed: ${e && (e.message || e)}`;
  }
}

export const has = (text) => norm(words(g.document.body, concealed)).includes(norm(text));
/** Why the last step's form was not sent, which may only be known once its jobs have run. */
export const why = () => blocked;
