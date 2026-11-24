// window.pane for a Pane app's page. Injected by the host at document start into the
// main frame, and only defines anything when the page is on the app's own origin.
// The two upper-case names below are filled in by the host before injection.
(() => {
  'use strict';
  const ORIGIN = __PANE_ORIGIN__;
  const APP = __PANE_APP__;
  if (location.origin !== ORIGIN) return;
  if (Object.getOwnPropertyDescriptor(window, 'pane')) return;

  // Everything below lives in this closure: page script cannot reach the pending calls or
  // the listeners, and cannot replace window.pane or window.__pane (they are
  // non-writable and non-configurable).
  const post = window.ipc.postMessage.bind(window.ipc);
  const stringify = JSON.stringify;
  const pending = new Map();
  const listeners = {
    'pane:update-progress': new Set(), 'pane:update-ready': new Set(), 'pane:open': new Set(),
    'pane:menu': new Set(), 'pane:drop': new Set(),
  };
  const MAX_MESSAGE = 4 * 1024 * 1024;
  const MAX_WRITE_MESSAGE = 140 * 1024 * 1024; // fs.write: up to 100 MB of data, as base64
  const MAX_FILE = 100 * 1024 * 1024;

  // Call ids start at a random number in each document (below 2**52, so they stay exact in
  // JavaScript numbers and below the host's 2**53 limit). Replies go to the window, not the
  // document, so a reply that arrives after a reload must not match a call of the new page.
  const seed = new Uint32Array(2);
  const random = window.crypto && window.crypto.getRandomValues ? window.crypto.getRandomValues.bind(window.crypto) : null;
  if (random) random(seed); else { seed[0] = Math.random() * 4294967296; seed[1] = Math.random() * 4294967296; }
  let nextId = (seed[0] & 0xfffff) * 4294967296 + seed[1] + 1;

  const call = (method, ...args) => new Promise((resolve, reject) => {
    const id = nextId++;
    pending.set(id, { resolve, reject });
    try {
      const text = stringify({ id, method, args });
      const cap = method === 'fs.write' ? MAX_WRITE_MESSAGE : MAX_MESSAGE;
      if (text.length > cap) throw Object.assign(new Error(method === 'fs.write' ? 'That is over 100 MB, which is the most Pane writes at once.' : 'The message is too large (over 4 MB).'), { code: method === 'fs.write' ? 'failed' : 'invalid' });
      post(text);
    } catch (err) {
      pending.delete(id);
      reject(err);
    }
  });

  const subscribe = (event, fn, what) => {
    if (typeof fn !== 'function') throw new TypeError(`${what}(function)`);
    listeners[event].add(fn);
    return () => { listeners[event].delete(fn); };
  };

  const deliver = (event, data) => {
    for (const fn of [...listeners[event]]) {
      try { fn(data); } catch (err) { console.error(err); }
    }
  };

  // Bytes cross the bridge as base64 text.
  const toBase64 = (bytes) => {
    let out = '';
    for (let i = 0; i < bytes.length; i += 0x8000) out += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
    return btoa(out);
  };
  const fromBase64 = (text) => {
    const bin = atob(text);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return bytes;
  };
  const asBytes = (data) => {
    if (data instanceof Uint8Array) return data;
    if (data instanceof ArrayBuffer) return new Uint8Array(data);
    if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    return null;
  };

  // navigator.geolocation: WebKit asks the system itself, without asking the host, so the
  // page's own entry points ask first. (Defence in depth: the launcher's Info.plist only
  // carries a location description for apps that declare "geolocation".)
  try {
    const proto = window.Geolocation && window.Geolocation.prototype;
    if (proto && navigator.geolocation) {
      const { getCurrentPosition, watchPosition, clearWatch } = proto;
      const watches = new Map();
      let nextWatch = 1;
      const denied = () => ({ code: 1, message: 'User denied Geolocation', PERMISSION_DENIED: 1, POSITION_UNAVAILABLE: 2, TIMEOUT: 3 });
      const ask = () => call('permission.require', 'geolocation');
      proto.getCurrentPosition = function (ok, fail, options) {
        ask().then(() => getCurrentPosition.call(this, ok, fail, options), () => { if (typeof fail === 'function') fail(denied()); });
      };
      proto.watchPosition = function (ok, fail, options) {
        const mine = nextWatch++;
        const entry = { real: null, cleared: false };
        watches.set(mine, entry);
        ask().then(() => { if (!entry.cleared) entry.real = watchPosition.call(this, ok, fail, options); },
          () => { if (typeof fail === 'function') fail(denied()); });
        return mine;
      };
      proto.clearWatch = function (id) {
        const entry = watches.get(id);
        if (!entry) return clearWatch.call(this, id);
        entry.cleared = true;
        watches.delete(id);
        if (entry.real !== null) clearWatch.call(this, entry.real);
        return undefined;
      };
    }
  } catch (err) { /* leave geolocation as it is */ }

  const bridge = Object.freeze({
    resolve(id, value) {
      const p = pending.get(id);
      if (p) { pending.delete(id); p.resolve(value); }
    },
    reject(id, error) {
      const p = pending.get(id);
      if (!p) return;
      pending.delete(id);
      const err = new Error((error && error.message) || 'Something went wrong.');
      err.code = (error && error.code) || 'failed';
      p.reject(err);
    },
    emit(name, payload) {
      if (Object.prototype.hasOwnProperty.call(listeners, name)) deliver(name, payload);
    },
  });

  const pane = Object.freeze({
    app: Object.freeze({ ...APP }),

    window: Object.freeze({
      // pane.window.open('settings.html', { width: 480, height: 360, key: 'settings' })
      open: (page, options) => call('window.open', page, options === undefined ? {} : options),
      close: () => call('window.close'),
      minimize: () => call('window.minimize'),
      toggleMaximize: () => call('window.toggleMaximize'),
    }),

    openExternal: (url) => call('openExternal', url),

    // Links and files the system opened this app with; delivery comes with the install flow.
    onOpen: (fn) => {
      const stop = subscribe('pane:open', fn, 'pane.onOpen');
      call('onOpen').then((queued) => { for (const request of queued || []) deliver('pane:open', request); }, () => {});
      return stop;
    },

    // Files the person dropped on this window (needs "files"); the listener gets handles.
    onDrop: (fn) => subscribe('pane:drop', fn, 'pane.onDrop'),

    dialog: Object.freeze({
      open: (options) => call('dialog.open', options === undefined ? {} : options),
      save: (options) => call('dialog.save', options === undefined ? {} : options),
      message: (options) => call('dialog.message', options),
      confirm: (message, options) => call('dialog.confirm', message, options === undefined ? {} : options),
    }),

    fs: Object.freeze({
      read: (file, options) => call('fs.read', file, options === undefined ? {} : options)
        .then((data) => (options && options.as === 'bytes' ? fromBase64(data) : data)),
      write: (file, data) => {
        const bytes = asBytes(data);
        if (bytes && bytes.length > MAX_FILE) return Promise.reject(Object.assign(new Error('That is over 100 MB, which is the most Pane writes at once.'), { code: 'failed' }));
        return call('fs.write', file, bytes ? { base64: toBase64(bytes) } : data);
      },
    }),

    menu: Object.freeze({
      set: (menus) => call('menu.set', menus),
      popup: (items, at) => call('menu.popup', items, at === undefined ? null : at),
      // Clicks on the app's menu items: the listener gets the item's id.
      onClick: (fn) => {
        if (typeof fn !== 'function') throw new TypeError('pane.menu.onClick(function)');
        return subscribe('pane:menu', (payload) => fn(payload && payload.id), 'pane.menu.onClick');
      },
    }),

    shell: Object.freeze({
      showItemInFolder: (file) => call('shell.showItemInFolder', file),
    }),

    notify: (options) => call('notify', options),

    store: Object.freeze({
      // Missing keys read as undefined.
      get: (key) => call('store.get', key).then((r) => (r === null ? undefined : r.v)),
      // Setting undefined deletes the key, like JSON has no undefined.
      set: (key, value) => (value === undefined ? call('store.delete', key) : call('store.set', key, value)),
      delete: (key) => call('store.delete', key),
      keys: () => call('store.keys'),
      all: () => call('store.all'),
    }),

    secrets: Object.freeze({
      get: (name) => call('secrets.get', name),
      set: (name, value) => call('secrets.set', name, value),
      delete: (name) => call('secrets.delete', name),
    }),

    updates: Object.freeze({
      check: () => call('updates.check'),
      download: () => call('updates.download'),
      restartToUpdate: () => { call('updates.restartToUpdate').catch((err) => console.error(err)); },
      onProgress: (fn) => subscribe('pane:update-progress', fn, 'pane.updates.onProgress'),
      onReady: (fn) => subscribe('pane:update-ready', fn, 'pane.updates.onReady'),
    }),
  });

  Object.defineProperty(window, 'pane', { value: pane, writable: false, configurable: false, enumerable: true });
  Object.defineProperty(window, '__pane', { value: bridge, writable: false, configurable: false, enumerable: false });
})();
