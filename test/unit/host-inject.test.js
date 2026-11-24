'use strict';
// The page side of the Rust host's window.pane (host/crates/pane-host/src/bridge/inject.js),
// run in a vm with a fake window. Run: npm test

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const nodeCrypto = require('crypto');

const SOURCE = fs.readFileSync(path.join(__dirname, '..', '..', 'host', 'crates', 'pane-host', 'src', 'bridge', 'inject.js'), 'utf8')
  .replace('__PANE_ORIGIN__', JSON.stringify('pane-app://abc'))
  .replace('__PANE_APP__', JSON.stringify({ id: 'a', name: 'A', version: '1.0.0', dev: false, pane: '0.1.0' }));

// One "document": its own window, with the messages it posted collected in `posted`.
function load(extra = {}) {
  const posted = [];
  const window = {
    ipc: { postMessage: (text) => posted.push(JSON.parse(text)) },
    crypto: { getRandomValues: (a) => nodeCrypto.randomFillSync(a) },
    ...extra,
  };
  window.window = window;
  const context = vm.createContext({
    window, location: { origin: 'pane-app://abc' }, navigator: {}, console, JSON, Uint32Array, Uint8Array, ArrayBuffer, Map, Set, Promise, Object, Error, TypeError,
    btoa: (s) => Buffer.from(s, 'latin1').toString('base64'), atob: (s) => Buffer.from(s, 'base64').toString('latin1'), String, Math,
  });
  vm.runInContext(SOURCE, context);
  return { window, posted, pane: window.pane, bridge: window.__pane };
}

test('each document starts its call ids at a different random number', () => {
  const first = load();
  const second = load();
  first.pane.store.get('k').catch(() => {});
  second.pane.store.get('k').catch(() => {});
  const [a, b] = [first.posted[0].id, second.posted[0].id];
  assert.notEqual(a, b);
  for (const id of [a, b]) assert.ok(Number.isSafeInteger(id) && id > 1 && id < 2 ** 53, `id ${id}`);
  first.pane.store.get('k').catch(() => {});
  assert.equal(first.posted[1].id, a + 1, 'ids count up from the start');
});

test('a reply meant for the page before a reload does not settle a call of the page after it', async () => {
  const before = load();
  before.pane.dialog.confirm('Sure?').catch(() => {}); // still open when the page reloads
  const staleId = before.posted[0].id;
  const after = load(); // the reloaded document
  let settled = 'pending';
  after.pane.store.get('k').then(() => { settled = 'resolved'; }, () => { settled = 'rejected'; });
  const ownId = after.posted[0].id;
  // The host answers the old call to the window, which now holds the new document.
  after.bridge.resolve(staleId, true);
  after.bridge.reject(staleId, { code: 'failed', message: 'late' });
  await new Promise((r) => setImmediate(r));
  assert.equal(settled, 'pending', 'the stale reply did not touch the new call');
  after.bridge.resolve(ownId, null);
  await new Promise((r) => setImmediate(r));
  assert.equal(settled, 'resolved');
});

test('bytes cross as base64 and come back as a Uint8Array', async () => {
  const doc = load();
  const written = doc.pane.fs.write({ handle: 'h', name: 'n' }, new Uint8Array([0, 255, 1]));
  assert.deepEqual(doc.posted[0].args[1], { base64: 'AP8B' });
  doc.bridge.resolve(doc.posted[0].id, true);
  assert.equal(await written, true);
  const read = doc.pane.fs.read({ handle: 'h', name: 'n' }, { as: 'bytes' });
  doc.bridge.resolve(doc.posted[1].id, 'AP8B');
  const bytes = await read;
  assert.ok(bytes instanceof Uint8Array || Object.prototype.toString.call(bytes) === '[object Uint8Array]');
  assert.deepEqual([...bytes], [0, 255, 1]);
  const text = doc.pane.fs.read({ handle: 'h', name: 'n' });
  doc.bridge.resolve(doc.posted[2].id, 'hello');
  assert.equal(await text, 'hello');
});

test('the desktop tier is on window.pane, frozen, with the menu and drop listeners', () => {
  const { pane } = load();
  for (const name of ['dialog', 'fs', 'menu', 'shell', 'window']) assert.ok(Object.isFrozen(pane[name]), name);
  for (const fn of [pane.dialog.open, pane.dialog.save, pane.fs.read, pane.fs.write, pane.menu.set, pane.menu.popup, pane.menu.onClick, pane.shell.showItemInFolder, pane.notify, pane.onDrop, pane.window.minimize, pane.window.toggleMaximize]) {
    assert.equal(typeof fn, 'function');
  }
  assert.throws(() => pane.menu.onClick('nope'), TypeError);
  assert.throws(() => pane.onDrop(5), TypeError);
});

test('menu clicks and drops reach their listeners', () => {
  const { pane, bridge } = load();
  const seen = [];
  const stop = pane.menu.onClick((id) => seen.push(['menu', id]));
  pane.onDrop((files) => seen.push(['drop', files.map((f) => f.name)]));
  bridge.emit('pane:menu', { id: 'save' });
  bridge.emit('pane:drop', [{ handle: 'h', name: 'a.txt' }]);
  stop();
  bridge.emit('pane:menu', { id: 'ignored' });
  assert.deepEqual(seen, [['menu', 'save'], ['drop', ['a.txt']]]);
});

test('geolocation asks the host first and is refused when the host refuses', async () => {
  const calls = [];
  class Geolocation {
    getCurrentPosition(ok) { calls.push('real get'); ok({ coords: {} }); }
    watchPosition() { calls.push('real watch'); return 77; }
    clearWatch(id) { calls.push(`real clear ${id}`); }
  }
  const ctx = (() => {
    const posted = [];
    const window = { ipc: { postMessage: (t) => posted.push(JSON.parse(t)) }, crypto: { getRandomValues: (a) => nodeCrypto.randomFillSync(a) }, Geolocation };
    window.window = window;
    const navigator = { geolocation: new Geolocation() };
    const context = vm.createContext({ window, navigator, location: { origin: 'pane-app://abc' }, console, JSON, Uint32Array, Uint8Array, Map, Set, Promise, Object, Error, TypeError, btoa, atob, String, Math, ArrayBuffer });
    vm.runInContext(SOURCE, context);
    return { window, posted, navigator };
  })();
  let result;
  ctx.navigator.geolocation.getCurrentPosition(() => { result = 'position'; }, (e) => { result = `error ${e.code}`; });
  assert.equal(ctx.posted[0].method, 'permission.require');
  assert.deepEqual(ctx.posted[0].args, ['geolocation']);
  assert.deepEqual(calls, [], 'nothing reaches the system before the host answers');
  ctx.window.__pane.reject(ctx.posted[0].id, { code: 'permission', message: 'no' });
  await new Promise((r) => setImmediate(r));
  assert.equal(result, 'error 1');
  assert.deepEqual(calls, []);
  ctx.navigator.geolocation.getCurrentPosition(() => { result = 'position'; }, () => { result = 'error'; });
  ctx.window.__pane.resolve(ctx.posted[1].id, true);
  await new Promise((r) => setImmediate(r));
  assert.equal(result, 'position');
  assert.deepEqual(calls, ['real get']);
  // watch: the page gets an id at once; clearing before the answer cancels it.
  const id = ctx.navigator.geolocation.watchPosition(() => {}, () => {});
  ctx.navigator.geolocation.clearWatch(id);
  ctx.window.__pane.resolve(ctx.posted[2].id, true);
  await new Promise((r) => setImmediate(r));
  assert.deepEqual(calls, ['real get']);
});
