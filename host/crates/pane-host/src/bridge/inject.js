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
  const listeners = { 'pane:update-progress': new Set(), 'pane:update-ready': new Set(), 'pane:open': new Set() };
  const MAX_MESSAGE = 4 * 1024 * 1024;
  let nextId = 1;

  const call = (method, ...args) => new Promise((resolve, reject) => {
    const id = nextId++;
    pending.set(id, { resolve, reject });
    try {
      const text = stringify({ id, method, args });
      if (text.length > MAX_MESSAGE) throw Object.assign(new Error('The message is too large (over 4 MB).'), { code: 'invalid' });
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
    }),

    openExternal: (url) => call('openExternal', url),

    // Links and files the system opened this app with; delivery comes with the install flow.
    onOpen: (fn) => {
      const stop = subscribe('pane:open', fn, 'pane.onOpen');
      call('onOpen').then((queued) => { for (const request of queued || []) deliver('pane:open', request); }, () => {});
      return stop;
    },

    dialog: Object.freeze({
      message: (options) => call('dialog.message', options),
      confirm: (message, options) => call('dialog.confirm', message, options === undefined ? {} : options),
    }),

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
