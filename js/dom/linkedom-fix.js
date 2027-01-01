// linkedom puts the real firstChild, nextSibling, cloneNode... on subclasses and leaves stubs that
// return null on Node.prototype. Browsers have them on Node.prototype, and Svelte 5 takes the getters
// from there. Each stub now finds the nearest real one.
import { Node } from 'linkedom';
const base = Node.prototype;
for (const [name, stub] of Object.entries(Object.getOwnPropertyDescriptors(base))) {
  if (name === 'constructor') continue;
  for (const part of ['get', 'set', 'value']) {
    const own = stub[part];
    if (typeof own !== 'function') continue;
    const found = new Map();
    const real = (node) => {
      const kind = Object.getPrototypeOf(node);
      let f = found.get(kind);
      if (!f) {
        for (let p = kind; p && p !== base && !f; p = Object.getPrototypeOf(p)) { const d = Object.getOwnPropertyDescriptor(p, name); f = d && d[part]; }
        found.set(kind, f = f || own);
      }
      return f;
    };
    stub[part] = function (...args) { return real(this).apply(this, args); };
  }
  Object.defineProperty(base, name, stub);
}

// Tells the parser which element a piece of HTML is for.
import { Element } from 'linkedom';
import { parseIn } from './parser.js';
const wrap = (name, part, at) => {
  const property = Object.getOwnPropertyDescriptor(Element.prototype, name), old = property[part];
  property[part] = function (...args) { return parseIn(at(this, args[0]), () => old.apply(this, args)); };
  Object.defineProperty(Element.prototype, name, property);
};
wrap('innerHTML', 'set', (element) => element);
wrap('outerHTML', 'set', (element) => element.parentElement || element);
wrap('insertAdjacentHTML', 'value', (element, where) => (/^(beforebegin|afterend)$/i.test(where) && element.parentElement) || element);

// Its style objects take every name for a property, and fail on one that is a symbol, which Vue asks for.
import { parseHTML } from 'linkedom';
Object.setPrototypeOf(Object.getPrototypeOf(parseHTML('<p></p>').document.createElement('p').style), new Proxy(Map.prototype, { has: (map, key) => typeof key === 'symbol' || key in map }));

// linkedom has classes for forms and labels, and never makes those elements of them.
import { HTMLFormElement, HTMLLabelElement } from 'linkedom';
import { registerHTMLClass } from './node_modules/linkedom/esm/shared/register-html-class.js';
registerHTMLClass('form', HTMLFormElement);
registerHTMLClass('label', HTMLLabelElement);

// Its events call each listener on the target and not where it listens, stop at one that throws, and have
// no capture phase. Frameworks that hand events down from one place (Angular's zone.js, React) need all three.
import { EventTarget } from 'linkedom';
const listeners = new WeakMap();
const captures = (options) => !!(options && typeof options === 'object' ? options.capture : options);
const put = (name, value) => Object.defineProperty(EventTarget.prototype, name, { configurable: true, writable: true, value });
put('addEventListener', function (type, fn, options) {
  const signal = options?.signal; // options may be the capture flag alone
  if (!fn || signal?.aborted) return;
  const all = listeners.get(this) || listeners.set(this, new Map()).get(this);
  const list = all.get(type) || [];
  if (list.some((l) => l.fn === fn && l.capture === captures(options))) return;
  all.set(type, [...list, { fn, capture: captures(options), once: !!(options && options.once) }]);
  signal?.addEventListener('abort', () => this.removeEventListener(type, fn, options));
});
put('removeEventListener', function (type, fn, options) {
  const list = listeners.get(this)?.get(type);
  const old = list?.find((l) => l.fn === fn && l.capture === captures(options));
  if (!old) return;
  old.gone = true; // for a dispatch that is under way
  listeners.get(this).set(type, list.filter((l) => l !== old));
});
put('dispatchEvent', function (event) {
  // The window is an object of its own here: `_as` is what scripts know it by.
  const path = [];
  for (let node = this; node && path.length < 5000; node = node._getParent?.()) path.push(node);
  if (event.type === 'load' && path.length > 1 && path[path.length - 1]._as) path.pop();
  event.target = this._as || this;
  event._path = path.map((node) => ({ currentTarget: node._as || node, target: event.target }));
  const call = (node, capture) => {
    for (const l of listeners.get(node)?.get(event.type) || []) {
      if (l.capture !== capture || l.gone) continue;
      const on = node._as || node;
      if (l.once) node.removeEventListener(event.type, l.fn, l.capture);
      event.currentTarget = on;
      try {
        // `return false` says no only from a handler that was set as on…, not from a listener.
        if (typeof l.fn !== 'function') l.fn.handleEvent(event);
        else if (l.fn.call(on, event) === false && on[`on${event.type}`] === l.fn) event.preventDefault();
      } catch (error) { globalThis.__host.error(`${event.type} handler: ${error && (error.message || error)}`); }
      if (event._stopImmediatePropagationFlag) return;
    }
  };
  for (let i = path.length - 1; i >= 0 && !event.cancelBubble; i--) call(path[i], true);
  for (let i = 0; i < (event.bubbles ? path.length : 1) && !event.cancelBubble; i++) call(path[i], false);
  event.currentTarget = null;
  event._path = [];
  return !event.defaultPrevented;
});
