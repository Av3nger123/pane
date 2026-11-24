'use strict';
// The Rust host's app window, end to end (macOS):
//   1. two signed apps are installed into a temporary host home; their publisher
//      domain is a local http server (PANE_HOST_ALLOW_LOCALHOST=1)
//   2. `pane-host run <id>` opens app A; over the debug-only test socket we check
//      its origin, the CSP (a non-connect fetch is refused, the connect server is
//      reached over https with a test CA), that links to other origins go to the
//      browser and not the window, the error page after the page's process dies,
//      that a staged update is applied at launch, and that older version
//      folders are removed after the first load
//   3. app B does not see app A's localStorage, and each app has its own WebKit
//      data store
//   4. window.pane (the bridge): pane.app, no call/send/on, store, secrets (real
//      Keychain, skipped when CI is set), openExternal, dialogs (answered by
//      PANE_HOST_TEST_DIALOGS), updates errors, pane.window.open with remembered
//      bounds, locked-down window.pane/__pane, and that a message posted from an
//      about:blank frame is ignored
//   5. the desktop tier behind permissions: an undeclared permission is refused (no prompt);
//      a declared one is answered by the test hook (dev apps only) and remembered across a
//      relaunch; a damaged permissions.json fails and is never overwritten; dialog.open ->
//      fs.read / dialog.save -> fs.write round trips through handles (never paths); a forged
//      handle is refused; menus merge into the standard ones and clicks arrive as pane:menu
//      (page ids cannot reach host items); dropped files arrive as handles in the window
//      that got them; showItemInFolder; notify without a launcher fails clearly; real
//      native consent prompts and file panels; closing a window under an open sheet or
//      queued prompt settles every call
// Needs a debug build: cargo build -p pane-host (in host/). Run: npm run test:host

const assert = require('node:assert/strict');
const crypto = require('crypto');
const fs = require('fs');
const http = require('http');
const https = require('https');
const net = require('net');
const os = require('os');
const path = require('path');
const { spawn, execFileSync } = require('child_process');
const { signApp } = require('../../src/core/app-signature');
const { appKey } = require('../../src/core/app-key');
const { waitFor, sleep } = require('./lib/cdp');

const ROOT = path.join(__dirname, '..', '..');
const HOST = path.join(ROOT, 'host', 'target', 'debug', 'pane-host');
const KEY_PEM = fs.readFileSync(path.join(ROOT, 'test', 'vectors', 'test-key.pem'), 'utf8');
const ok = (text) => console.log(`ok  ${text}`);

function keySha256Hex(privatePem) {
  const spki = crypto.createPublicKey(privatePem).export({ type: 'spki', format: 'der' });
  return crypto.createHash('sha256').update(spki).digest('hex');
}

// What the host uses as the WKWebsiteDataStore identifier, upper-case like NSUUID.
function dataStoreUuid(key) {
  const h = crypto.createHash('sha256').update(`pane-store:${key}`).digest().subarray(0, 16).toString('hex').toUpperCase();
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}

function listen(server) {
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve(server.address().port)));
}

// A CA and a server certificate for 127.0.0.1 signed by it.
function makeTls(dir) {
  fs.mkdirSync(dir, { recursive: true });
  const f = (n) => path.join(dir, n);
  fs.writeFileSync(f('ca.cnf'), '[req]\ndistinguished_name=dn\nx509_extensions=v3\n[dn]\n[v3]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\n');
  fs.writeFileSync(f('server.ext'), 'basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1\n');
  const ssl = (...args) => execFileSync('openssl', args, { cwd: dir, stdio: 'pipe' });
  ssl('req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-keyout', 'ca.key', '-out', 'ca.pem', '-days', '7', '-subj', '/CN=Pane host e2e test CA', '-config', 'ca.cnf');
  ssl('req', '-newkey', 'rsa:2048', '-nodes', '-keyout', 'server.key', '-out', 'server.csr', '-subj', '/CN=127.0.0.1');
  ssl('x509', '-req', '-in', 'server.csr', '-CA', 'ca.pem', '-CAkey', 'ca.key', '-CAcreateserial', '-out', 'server.pem', '-days', '7', '-sha256', '-extfile', 'server.ext');
  return { ca: f('ca.pem'), key: fs.readFileSync(f('server.key')), cert: fs.readFileSync(f('server.pem')) };
}

// A signed bundle (root layout) packed as a .paneapp (tar.gz).
function makeApp(work, { id, name, version, domain, connect, permissions }) {
  const dir = path.join(work, `src-${id}-${version}`);
  fs.mkdirSync(dir, { recursive: true });
  const publisher = { name: 'Host E2E', domain };
  fs.writeFileSync(path.join(dir, 'pane.json'), `${JSON.stringify({
    id, name, version, start: 'index.html', publisher, connect, ...(permissions ? { permissions } : {}),
    window: { width: 640, height: 480, titleBar: 'hidden', background: { light: '#fafafa', dark: '#202020' } },
  }, null, 2)}\n`);
  fs.writeFileSync(path.join(dir, 'index.html'), `<!doctype html><html><head><meta charset="utf-8"><title>${name}</title><script src="app.js"></script></head><body><h1>${name} ${version}</h1></body></html>\n`);
  fs.writeFileSync(path.join(dir, 'app.js'), 'window.appLoaded = true;\n');
  signApp(dir, { id, version, publisher: publisher.name }, KEY_PEM);
  const out = path.join(work, `${id}-${version}.paneapp`);
  execFileSync('tar', ['-czf', out, '-C', dir, '.'], { env: { ...process.env, COPYFILE_DISABLE: '1' } });
  return out;
}

// One JSON request per line over the host's debug-only test socket.
class TestSocket {
  static async open(file, child) {
    await waitFor(() => {
      if (child.exitCode !== null) throw new Error(`pane-host exited early (${child.exitCode}): ${child.stderrText}`);
      return fs.existsSync(file);
    }, 'the test socket', 30000);
    const sock = net.createConnection(file);
    await new Promise((resolve, reject) => { sock.once('connect', resolve); sock.once('error', reject); });
    return new TestSocket(sock);
  }

  constructor(sock) {
    this.sock = sock;
    this.buf = '';
    this.waiting = [];
    sock.setEncoding('utf8');
    sock.on('data', (d) => {
      this.buf += d;
      let i;
      while ((i = this.buf.indexOf('\n')) >= 0) {
        const line = this.buf.slice(0, i);
        this.buf = this.buf.slice(i + 1);
        this.waiting.shift()(JSON.parse(line));
      }
    });
  }

  request(obj, timeout = 20000) {
    return new Promise((resolve, reject) => {
      const t = setTimeout(() => reject(new Error(`no answer to ${JSON.stringify(obj)}`)), timeout);
      this.waiting.push((v) => { clearTimeout(t); resolve(v); });
      this.sock.write(`${JSON.stringify(obj)}\n`);
    });
  }

  // Runs a function body in the page; it may await and return.
  async eval(js) {
    const res = await this.request({ eval: js });
    if ('error' in res) throw new Error(`page error: ${res.error}`);
    return res.value;
  }

  close() { this.sock.destroy(); }
}

async function main() {
  if (process.platform !== 'darwin') { console.log('The host window test runs on macOS.'); return; }
  if (!fs.existsSync(HOST)) throw new Error(`No debug build at ${HOST}. Run: (cd host && cargo build -p pane-host)`);

  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'pane-host-window-'));
  const home = path.join(work, 'home');
  const openLog = path.join(work, 'open.log');
  const children = [];
  const servers = [];
  const stores = [];
  try {
    // ---- servers: the publisher's domain (http) and a connect origin (https) ----
    const domainServer = http.createServer((req, res) => {
      if (req.url !== '/.well-known/pane.json') { res.writeHead(404).end(); return; }
      res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify({ format: 1, keys: [keySha256Hex(KEY_PEM)] }));
    });
    servers.push(domainServer);
    const domain = `127.0.0.1:${await listen(domainServer)}`;

    const tls = makeTls(path.join(work, 'tls'));
    const connectHits = [];
    const apiServer = https.createServer({ key: tls.key, cert: tls.cert }, (req, res) => {
      connectHits.push({ url: req.url, origin: req.headers.origin });
      res.writeHead(200, { 'content-type': 'application/json', 'access-control-allow-origin': '*' }).end(JSON.stringify({ pong: true }));
    });
    servers.push(apiServer);
    const api = `https://127.0.0.1:${await listen(apiServer)}`;
    ok(`publisher domain at http://${domain}, connect server at ${api} (test CA)`);

    // ---- install two apps; A twice (1.0.0 then 1.1.0) ----
    const suffix = crypto.randomBytes(3).toString('hex');
    const A = { id: `host-e2e-a-${suffix}`, name: 'Host Test A' };
    const B = { id: `host-e2e-b-${suffix}`, name: 'Host Test B' };
    const C = { id: `host-e2e-c-${suffix}`, name: 'Host Test C' };
    const D = { id: `host-e2e-d-${suffix}`, name: 'Host Test D' };
    A.key = appKey(domain, A.id);
    B.key = appKey(domain, B.id);
    C.key = appKey(domain, C.id);
    D.key = appKey(domain, D.id);
    const env = { ...process.env, PANE_HOST_HOME: home, PANE_HOST_ALLOW_LOCALHOST: '1' };
    // Async: this process also serves the publisher's domain, so it must not block.
    const install = (file) => new Promise((resolve, reject) => {
      const c = spawn(HOST, ['install', file], { env, stdio: ['ignore', 'pipe', 'pipe'] });
      let out = '';
      let err = '';
      c.stdout.on('data', (d) => { out += d; });
      c.stderr.on('data', (d) => { err += d; });
      c.on('error', reject);
      c.on('close', (code) => (code === 0 ? resolve(out.trim()) : reject(new Error(`install failed (${code}): ${err}`))));
    });
    await install(makeApp(work, { ...A, version: '1.0.0', domain, connect: [api] }));
    assert.equal(await install(makeApp(work, { ...A, version: '1.1.0', domain, connect: [api] })), `${A.id} pane-app://${A.key}`);
    assert.equal(await install(makeApp(work, { ...B, version: '1.0.0', domain, connect: [api], permissions: ['files'] })), `${B.id} pane-app://${B.key}`);
    await install(makeApp(work, { ...C, version: '1.0.0', domain, connect: [api], permissions: ['files', 'geolocation', 'camera'] }));
    await install(makeApp(work, { ...D, version: '1.0.0', domain, connect: [api], permissions: ['notifications'] }));
    const aDir = path.join(home, 'apps', A.id);
    assert.ok(fs.existsSync(path.join(aDir, '1.0.0')) && fs.existsSync(path.join(aDir, '1.1.0')), 'both versions of A are on disk before launch');
    ok(`installed ${A.id} 1.0.0 and 1.1.0, and ${B.id} 1.0.0`);
    // A downloaded update for A (1.2.0), staged as Task 6's download leaves it: applied at launch.
    makeApp(work, { ...A, version: '1.2.0', domain, connect: [api] });
    fs.cpSync(path.join(work, `src-${A.id}-1.2.0`), path.join(aDir, 'staged'), { recursive: true });

    // testDialogs: true -> {"message":1}; an object -> that JSON. `dev` runs the app as a dev
    // app (PANE_HOST_TEST_DEV), the only kind the test answers apply to.
    const runApp = async (app, { trustTestCa = true, testDialogs = true, dev = false } = {}) => {
      const socket = path.join(work, `${app.id}-${crypto.randomBytes(2).toString('hex')}.sock`);
      const runEnv = { ...env, PANE_HOST_TEST_SOCKET: socket, PANE_HOST_TEST_OPEN_LOG: openLog };
      if (testDialogs) runEnv.PANE_HOST_TEST_DIALOGS = typeof testDialogs === 'object' ? JSON.stringify(testDialogs) : '{"message":1}';
      if (dev) runEnv.PANE_HOST_TEST_DEV = '1';
      if (trustTestCa) runEnv.PANE_HOST_TEST_CA = tls.ca;
      const child = spawn(HOST, ['run', app.id], {
        env: runEnv,
        stdio: ['ignore', 'ignore', 'pipe'],
      });
      child.stderrText = '';
      child.stderr.on('data', (d) => { child.stderrText += d; });
      children.push(child);
      const page = await TestSocket.open(socket, child);
      await waitFor(async () => (await page.eval('return document.readyState === "complete" && window.appLoaded === true')), `${app.name}'s page`, 30000);
      return { child, page };
    };
    const quit = async (child) => {
      child.kill('SIGTERM');
      await waitFor(() => child.exitCode !== null || child.signalCode !== null, 'pane-host to quit', 10000);
    };

    // ---- app A ----
    const a = await runApp(A);
    assert.equal(await a.page.eval('return location.origin'), `pane-app://${A.key}`);
    assert.equal(await a.page.eval('return location.href'), `pane-app://${A.key}/index.html`);
    assert.equal(await a.page.eval('return document.querySelector("h1").textContent'), 'Host Test A 1.2.0');
    assert.equal(fs.readFileSync(path.join(aDir, 'current'), 'utf8').trim(), '1.2.0');
    assert.ok(!fs.existsSync(path.join(aDir, 'staged')), 'the staged update was moved into place');
    ok(`app A runs at pane-app://${A.key}, on the staged update (1.2.0) applied at launch`);

    // The CSP header is on the app's responses, 404s included.
    const policy = await a.page.eval(`
      const page = await fetch('/index.html');
      const missing = await fetch('/missing.js');
      return { page: page.headers.get('content-security-policy'), missing: missing.status, missingCsp: missing.headers.get('content-security-policy') };`);
    const expectedCsp = `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' ${api}; frame-src 'none'; object-src 'none'; base-uri 'none'`;
    assert.equal(policy.page, expectedCsp);
    assert.equal(policy.missing, 404);
    assert.equal(policy.missingCsp, expectedCsp);
    ok('every pane-app:// response carries the pinned CSP, the 404 too');

    // A fetch to an origin not in "connect" is refused by the CSP.
    const refused = await a.page.eval(`
      const violations = [];
      document.addEventListener('securitypolicyviolation', (e) => violations.push(e.violatedDirective + ' ' + e.blockedURI));
      let outcome;
      try { await fetch('https://example.com/'); outcome = 'resolved'; } catch (e) { outcome = 'rejected: ' + e.name; }
      await new Promise((r) => setTimeout(r, 200));
      return { outcome, violations };`);
    assert.match(refused.outcome, /^rejected/);
    assert.ok(refused.violations.some((v) => v.startsWith('connect-src') && v.includes('example.com')), JSON.stringify(refused));
    ok(`fetch("https://example.com") is refused by the CSP (${refused.violations[0]})`);

    // A fetch to the "connect" origin over https resolves (the test CA is trusted
    // only through PANE_HOST_TEST_CA in debug builds).
    const reached = await a.page.eval(`
      const violations = [];
      document.addEventListener('securitypolicyviolation', (e) => violations.push(e.violatedDirective));
      try {
        const r = await fetch('${api}/ping');
        return { status: r.status, body: await r.json(), violations };
      } catch (e) { return { error: String(e), violations }; }`);
    assert.deepEqual(reached, { status: 200, body: { pong: true }, violations: [] });
    assert.ok(connectHits.some((h) => h.url === '/ping' && h.origin === `pane-app://${A.key}`), JSON.stringify(connectHits));
    ok(`fetch("${api}/ping") resolves, with Origin pane-app://${A.key}`);

    // Links and window.open to other origins open in the browser, not in the window.
    await a.page.eval(`localStorage.setItem('who', 'A'); return true;`);
    const after = await a.page.eval(`
      const link = document.createElement('a');
      link.href = 'https://example.org/';
      link.textContent = 'out';
      document.body.append(link);
      link.click();
      const popup = window.open('https://example.net/path', '_blank');
      await new Promise((r) => setTimeout(r, 1000));
      return { href: location.href, popup: popup === null };`);
    assert.deepEqual(after, { href: `pane-app://${A.key}/index.html`, popup: true });
    await waitFor(() => fs.existsSync(openLog) && fs.readFileSync(openLog, 'utf8').includes('https://example.net/path'), 'the open log', 5000);
    const opened = fs.readFileSync(openLog, 'utf8').trim().split('\n');
    assert.ok(opened.includes('https://example.org/'), opened.join(', '));
    assert.ok(opened.includes('https://example.net/path'), opened.join(', '));
    ok(`clicking a link to https://example.org/ leaves the page where it is and opens the browser (${opened.join(', ')})`);

    // ---- the bridge: window.pane ----
    const pane = await a.page.eval(`
      return {
        type: typeof window.pane,
        app: JSON.parse(JSON.stringify(pane.app)),
        appFrozen: Object.isFrozen(pane.app),
        paneFrozen: Object.isFrozen(pane),
        call: pane.call === undefined, send: pane.send === undefined, on: pane.on === undefined,
        bridge: typeof window.__pane,
      };`);
    assert.equal(pane.type, 'object');
    assert.deepEqual({ ...pane.app, pane: typeof pane.app.pane }, { id: A.id, name: A.name, version: '1.2.0', dev: false, pane: 'string' });
    assert.ok(pane.appFrozen && pane.paneFrozen);
    assert.ok(pane.call && pane.send && pane.on, 'pane.call, pane.send and pane.on are not defined');
    assert.equal(pane.bridge, 'object');
    ok(`pane.app is ${JSON.stringify(pane.app)}, frozen; pane.call, pane.send and pane.on are undefined`);

    const store = await a.page.eval(`
      await pane.store.set('k', 1);
      const got = await pane.store.get('k');
      await pane.store.set('o', { n: [1, null, 'x'] });
      return { got, missing: (await pane.store.get('nope')) === undefined, o: await pane.store.get('o'), keys: await pane.store.keys() };`);
    assert.deepEqual(store, { got: 1, missing: true, o: { n: [1, null, 'x'] }, keys: ['k', 'o'] });
    assert.deepEqual(JSON.parse(fs.readFileSync(path.join(home, 'data', A.id, 'store.json'), 'utf8')), { k: 1, o: { n: [1, null, 'x'] } });
    ok('pane.store.set("k", 1), then get("k") === 1; the value is in data/<id>/store.json');

    // window.pane and window.__pane cannot be replaced or removed by page script.
    const locked = await a.page.eval(`
      const out = {};
      const before = window.pane;
      window.pane = { store: { get: async () => 'spoofed' } }; // ignored in sloppy mode
      out.deleted = delete window.pane;
      try { Object.defineProperty(window, 'pane', { value: 1 }); out.define = 'allowed'; } catch (e) { out.define = e.name; }
      try { Object.defineProperty(window, '__pane', { value: 1 }); out.defineBridge = 'allowed'; } catch (e) { out.defineBridge = e.name; }
      try { window.__pane = {}; } catch {}
      out.same = window.pane === before;
      out.get = await window.pane.store.get('k');
      const desc = Object.getOwnPropertyDescriptor(window, 'pane');
      out.desc = { writable: desc.writable, configurable: desc.configurable };
      return out;`);
    assert.deepEqual(locked, { deleted: false, define: 'TypeError', defineBridge: 'TypeError', same: true, get: 1, desc: { writable: false, configurable: false } });
    ok('window.pane and window.__pane are non-writable and non-configurable; a spoofing assignment changes nothing');

    // Bad arguments are refused by the host with code "invalid" (a rejected promise with .code).
    const bad = await a.page.eval(`
      const code = async (p) => { try { await p; return 'resolved'; } catch (e) { return e.code + ': ' + e.message; } };
      return {
        key: await code(pane.store.get('bad key')),
        big: await code(pane.store.set('big', 'x'.repeat(1024 * 1024 + 1))),
        file: await code(pane.openExternal('file:///Applications/Calculator.app')),
        origin: await code(pane.window.open('https://example.com/x')),
      };`);
    // Calls the host cannot read still settle: over 4 MB (the Rust side is covered by a unit
    // test) and nested deeper than 128 levels.
    const unreadable = await a.page.eval(`
      const code = async (p) => { try { await p; return 'resolved'; } catch (e) { return e.code + ': ' + e.message; } };
      let nested = 1;
      for (let i = 0; i < 200; i++) nested = [nested];
      const out = {
        local: await code(pane.store.set('k', 'x'.repeat(5e6))),
        deep: await code(pane.store.set('k', nested)),
      };
      return out;`);
    assert.match(unreadable.local, /^invalid: The message is too large/);
    assert.match(unreadable.deep, /^invalid: .*nested more than 128/);
    ok(`pane.store.set("k", "x".repeat(5e6)) rejects (${unreadable.local}); 200-level nesting rejects (${unreadable.deep})`);

    assert.match(bad.key, /^invalid: /);
    assert.match(bad.big, /^failed: pane\.store is full \(1 MB\)/);
    assert.match(bad.file, /^invalid: /);
    assert.match(bad.origin, /^invalid: pane\.window\.open opens pages of this app only/);
    ok('invalid arguments reject with a code (store key, 1 MB cap, file: URL, other-origin window)');

    assert.equal(await a.page.eval(`return await pane.openExternal('https://example.org/bridge?x=1')`), true);
    await waitFor(() => fs.readFileSync(openLog, 'utf8').includes('https://example.org/bridge?x=1'), 'openExternal to reach the open log', 5000);
    ok('pane.openExternal("https://example.org/bridge?x=1") goes to the browser hand-off');

    // PANE_HOST_TEST_DIALOGS is set for this process, but A is not a dev app: the answer is
    // ignored and a real sheet opens (the test answer would have been button 1, false).
    await a.page.eval(`window.__confirm = pane.dialog.confirm('Delete it?', { okLabel: 'Delete' }); return true;`);
    await waitFor(async () => (await a.page.request({ sheet: true })).value === true, 'the alert sheet of a non-dev app', 10000);
    await a.page.request({ sheet: 0 });
    assert.equal(await a.page.eval('return await window.__confirm'), true);
    ok('PANE_HOST_TEST_DIALOGS is ignored for an app that is not a dev app: pane.dialog.confirm opens a real sheet (button 0 gave true, not the test answer false)');

    const upd = await a.page.eval(`
      let msg;
      try { await pane.updates.check(); msg = 'resolved'; } catch (e) { msg = e.code + ': ' + e.message; }
      const stop = pane.updates.onProgress(() => {});
      const stopReady = pane.updates.onReady(() => {});
      return { msg, stops: [typeof stop, typeof stopReady] };`);
    assert.match(upd.msg, /^failed: .*update address/);
    assert.deepEqual(upd.stops, ['function', 'function']);
    ok(`pane.updates.check() reaches pane-core (${upd.msg})`);

    if (process.env.CI) {
      console.log('skip  pane.secrets (CI is set: no login Keychain)');
    } else {
      const secrets = await a.page.eval(`
        const out = { before: await pane.secrets.get('e2e-token') };
        try {
          await pane.secrets.set('e2e-token', 's3cret');
          out.after = await pane.secrets.get('e2e-token');
        } finally {
          await pane.secrets.delete('e2e-token');
        }
        out.deleted = await pane.secrets.get('e2e-token');
        return out;`);
      assert.deepEqual(secrets, { before: null, after: 's3cret', deleted: null });
      ok(`pane.secrets round-trips through the Keychain (service dev.pane.app.${A.id}) and is removed`);
    }

    // A message posted from an about:blank frame is dropped; the same from the page works.
    const frame = await a.page.eval(`
      const f = document.createElement('iframe');
      document.body.append(f);
      const w = f.contentWindow;
      const out = { pane: typeof w.pane, ipc: typeof w.ipc, handler: typeof w.webkit.messageHandlers.ipc };
      w.webkit.messageHandlers.ipc.postMessage(JSON.stringify({ id: 1, method: 'store.set', args: ['spoof', 'from the frame'] }));
      await new Promise((r) => setTimeout(r, 700));
      out.spoof = (await pane.store.get('spoof')) === undefined ? 'absent' : 'present';
      window.ipc.postMessage(JSON.stringify({ id: 2, method: 'store.set', args: ['fromPage', 'ok'] }));
      await new Promise((r) => setTimeout(r, 700));
      out.fromPage = await pane.store.get('fromPage');
      f.remove();
      return out;`);
    assert.deepEqual(frame, { pane: 'undefined', ipc: 'undefined', handler: 'object', spoof: 'absent', fromPage: 'ok' });
    ok('a message from an about:blank frame (no window.pane there) is ignored; the page\'s own message is handled');
    await a.page.eval(`await pane.store.delete('fromPage'); return true;`);

    // pane.window.open: another window of the app, bounds remembered by key.
    const second = await a.page.eval(`
      const num = await pane.window.open('index.html#second', { width: 400, height: 300, key: 'second', title: 'Second' });
      const again = await pane.window.open('index.html', { key: 'second' });
      return { num, again };`);
    assert.deepEqual(second, { num: 2, again: 2 });
    assert.equal((await a.page.request({ windowCount: true })).value, 2);
    await waitFor(async () => (await a.page.request({ window: 2, eval: 'return document.readyState === "complete" && typeof pane === "object"' })).value === true, 'the second window', 15000);
    assert.equal((await a.page.request({ window: 2, eval: 'return location.href' })).value, `pane-app://${A.key}/index.html#second`);
    assert.equal((await a.page.request({ window: 2, eval: 'return pane.store.get("k")' })).value, 1);
    assert.equal(await a.page.eval('return location.href'), `pane-app://${A.key}/index.html`);
    ok('pane.window.open("index.html#second", {key}) opened window 2 with its own pane; the same key again focuses it');
    await a.page.request({ window: 2, eval: 'setTimeout(() => pane.window.close(), 0); return true;' });
    await waitFor(async () => (await a.page.request({ windowCount: true })).value === 1, 'window 2 to close', 10000);
    const windowsFile = JSON.parse(fs.readFileSync(path.join(home, 'data', A.id, 'windows.json'), 'utf8'));
    assert.equal(windowsFile.second.width, 400);
    assert.equal(windowsFile.second.height, 300);
    const third = await a.page.eval(`return await pane.window.open('index.html', { key: 'second', width: 700, height: 700 })`);
    assert.equal(third, 3);
    await waitFor(async () => (await a.page.request({ window: 3, eval: 'return document.readyState === "complete"' })).value === true, 'the reopened window', 15000);
    assert.deepEqual((await a.page.request({ window: 3, eval: 'return [innerWidth, innerHeight]' })).value, [400, 300]);
    ok(`window "second" closed and reopened at its remembered size (${JSON.stringify(windowsFile.second)}), not the 700x700 asked for`);
    await a.page.request({ window: 3, eval: 'setTimeout(() => pane.window.close(), 0); return true;' });
    await waitFor(async () => (await a.page.request({ windowCount: true })).value === 1, 'window 3 to close', 10000);

    // Older version folders go after the first successful load.
    await waitFor(() => !fs.existsSync(path.join(aDir, '1.0.0')) && !fs.existsSync(path.join(aDir, '1.1.0')), 'A 1.0.0 and 1.1.0 to be removed', 10000);
    assert.ok(fs.existsSync(path.join(aDir, '1.2.0', 'index.html')));
    ok('after the first load, the older version folders (1.0.0, 1.1.0) were removed; 1.2.0 stays');

    // The page's process dies: the window shows the error page with the app's name.
    const pid = (await a.page.request({ webContentPid: true })).value;
    assert.ok(Number.isInteger(pid) && pid > 0, `WebContent pid ${pid}`);
    process.kill(pid, 'SIGKILL');
    await waitFor(async () => {
      try { return (await a.page.eval('return document.body && document.body.innerText')).includes('Host Test A stopped working'); } catch { return false; }
    }, 'the error page', 15000);
    assert.equal(await a.page.eval('return document.getElementById("pane-reload").textContent'), 'Reload');
    assert.equal(await a.page.eval('return typeof window.pane + " " + typeof window.__pane'), 'undefined undefined', 'the error page has no window.pane');
    await a.page.eval('document.getElementById("pane-reload").click(); return true;');
    await waitFor(async () => {
      try { return (await a.page.eval('return location.origin === "pane-app://' + A.key + '" && window.appLoaded === true')); } catch { return false; }
    }, 'the app to reload', 15000);
    assert.equal(await a.page.eval('return localStorage.getItem("who")'), 'A');
    ok(`after the WebContent process (pid ${pid}) was killed, the error page named the app and Reload brought it back`);
    a.page.close();
    await quit(a.child);

    // ---- app B: its own origin and data; run without the test CA ----
    const b = await runApp(B, { trustTestCa: false, testDialogs: false });
    assert.equal(await b.page.eval('return location.origin'), `pane-app://${B.key}`);
    assert.equal(await b.page.eval('return localStorage.getItem("who")'), null);
    await b.page.eval(`localStorage.setItem('who', 'B'); return true;`);
    ok(`app B (pane-app://${B.key}) does not see app A's localStorage`);
    // Without PANE_HOST_TEST_CA the same connect fetch fails on the certificate (not the
    // CSP): the test CA is trusted only through the debug hook.
    const hitsBefore = connectHits.length;
    const untrusted = await b.page.eval(`
      const violations = [];
      document.addEventListener('securitypolicyviolation', (e) => violations.push(e.violatedDirective));
      try { await fetch('${api}/ping'); return { outcome: 'resolved', violations }; }
      catch (e) { return { outcome: 'rejected: ' + e.name, violations }; }`);
    assert.match(untrusted.outcome, /^rejected/);
    assert.deepEqual(untrusted.violations, []);
    assert.equal(connectHits.length, hitsBefore, 'no request reached the server over an untrusted connection');
    ok('without PANE_HOST_TEST_CA the connect fetch is refused on the certificate (no CSP violation, no request served)');

    // A real native alert (no test answer): a sheet opens on the window, a second one is
    // refused while it is open, and pressing a button settles the call.
    await b.page.eval(`window.__confirm = pane.dialog.confirm('Really?', { okLabel: 'Yes', detail: 'It cannot be undone.' }); return true;`);
    await waitFor(async () => (await b.page.request({ sheet: true })).value === true, 'the alert sheet', 10000);
    const refused2 = await b.page.eval(`try { await pane.dialog.message({ message: 'again' }); return 'resolved'; } catch (e) { return e.code + ': ' + e.message; }`);
    assert.match(refused2, /^failed: A dialog is already open/);
    assert.equal((await b.page.request({ sheet: 0 })).value, true);
    assert.equal(await b.page.eval('return await window.__confirm'), true);
    await waitFor(async () => (await b.page.request({ sheet: true })).value === false, 'the alert sheet to go', 5000);
    await b.page.eval(`window.__confirm = pane.dialog.confirm('Really?'); return true;`);
    await waitFor(async () => (await b.page.request({ sheet: true })).value === true, 'the second alert sheet', 10000);
    await b.page.request({ sheet: 1 });
    assert.equal(await b.page.eval('return await window.__confirm'), false);
    ok('pane.dialog.confirm shows a native sheet on the window; a second one is refused meanwhile; button 0 gives true, button 1 false');

    // ---- the desktop tier, app B (declares "files", not a dev app: real sheets only) ----
    const bPermissions = path.join(home, 'data', B.id, 'permissions.json');
    const errorOf = `async (p) => { try { const v = await p; return { v }; } catch (e) { return { code: e.code, message: e.message }; } }`;

    // Closing a window under an open sheet, with a consent prompt queued behind it, settles
    // every call: no worker is left waiting.
    const w2 = await b.page.eval(`return await pane.window.open('index.html', { key: 'w2' })`);
    assert.equal(w2, 2);
    await waitFor(async () => (await b.page.request({ window: 2, eval: 'return document.readyState === "complete" && typeof pane === "object"' })).value === true, "B's second window", 15000);
    await b.page.request({ window: 2, eval: `
      const settle = ${errorOf};
      window.__confirm = settle(pane.dialog.confirm('Keep this window?'));
      return true;` });
    await waitFor(async () => (await b.page.request({ window: 2, sheet: true })).value === true, "the sheet on B's second window", 10000);
    await b.page.request({ window: 2, eval: `
      const settle = ${errorOf};
      window.__open = settle(pane.dialog.open());
      return true;` });
    await waitFor(async () => (await b.page.request({ inFlight: true })).value === 2, 'the confirm and the open call to be waiting', 10000);
    assert.ok(!fs.existsSync(bPermissions), 'the consent prompt waits behind the sheet, unanswered');
    await b.page.request({ window: 2, eval: 'setTimeout(() => pane.window.close(), 0); return true;' });
    await waitFor(async () => (await b.page.request({ windowCount: true })).value === 1, "B's second window to close", 10000);
    await waitFor(async () => (await b.page.request({ inFlight: true })).value === 0, 'no call to be left waiting after the window closed', 10000);
    assert.ok(!fs.existsSync(bPermissions), 'a window closing is not an answer: nothing was stored');
    ok('closing a window under an open sheet (with a consent prompt queued behind it) settles both calls: no call is left in flight, nothing stored as an answer');

    // A real consent prompt: a sheet that names the app.
    await b.page.eval(`const settle = ${errorOf}; window.__open = settle(pane.dialog.open()); return true;`);
    await waitFor(async () => (await b.page.request({ sheet: true })).value === true, 'the consent prompt', 10000);
    const promptRaw = await b.page.request({ sheetText: true });  const promptText = promptRaw.value;
    assert.ok(promptText.includes('“Host Test B” wants to open and save files you choose'), JSON.stringify(promptText));
    assert.ok(promptText.includes('[Allow]') && promptText.includes('[Don’t Allow]'), JSON.stringify(promptText));
    await b.page.request({ sheet: 1 }); // Don't Allow
    const denied = await b.page.eval('return await window.__open');
    assert.equal(denied.code, 'permission');
    assert.match(denied.message, /Host Test B was not allowed to open and save files you choose/);
    assert.deepEqual(JSON.parse(fs.readFileSync(bPermissions, 'utf8')), { files: false });
    // The no is remembered: no sheet, same refusal.
    const again = await b.page.eval(`const settle = ${errorOf}; return await settle(pane.dialog.open());`);
    assert.equal(again.code, 'permission');
    assert.equal((await b.page.request({ sheet: true })).value, false, 'a remembered no is not asked again');
    ok(`a native consent prompt names the app (${promptText.filter((t) => !t.startsWith('[')).join(' / ')}); "Don't Allow" refuses with code permission and is remembered`);

    // Asked again after the file is removed (what Task 10's revoke does); Allow, then the real open panel.
    fs.rmSync(bPermissions);
    await b.page.eval(`const settle = ${errorOf}; window.__open = settle(pane.dialog.open({ filters: [{ name: 'Text', extensions: ['txt', 'md'] }] })); return true;`);
    await waitFor(async () => (await b.page.request({ sheet: true })).value === true, 'the consent prompt again', 10000);
    await b.page.request({ sheet: 0 }); // Allow
    await waitFor(async () => {
      const t = (await b.page.request({ sheetText: true })).value;
      return Array.isArray(t) && !t.some((x) => x.includes('wants to'));
    }, 'the open panel sheet', 10000);
    await b.page.request({ sheet: 0 }); // not the OK code: the panel is cancelled
    assert.deepEqual(await b.page.eval('return await window.__open'), { v: null });
    assert.deepEqual(JSON.parse(fs.readFileSync(bPermissions, 'utf8')), { files: true });
    ok('Allow is stored; the real open panel opens as a sheet and cancelling it gives null');
    b.page.close();
    await quit(b.child);


    // ---- the desktop tier, app C (dev app; "files", "geolocation", "camera"; not "notifications") ----
    const picks = path.join(work, 'picks');
    fs.mkdirSync(picks);
    const inFile = path.join(picks, 'in.txt');
    const outFile = path.join(picks, 'out.txt');
    const dropFile = path.join(picks, 'drop.txt');
    fs.writeFileSync(inFile, 'héllo from in.txt');
    fs.writeFileSync(dropFile, 'dropped');
    const cPermissions = path.join(home, 'data', C.id, 'permissions.json');
    const settle = 'const settle = async (p) => { try { return { v: await p }; } catch (e) { return { code: e.code, message: e.message }; } };';
    const answers = { message: 1, open: [inFile], save: outFile, permission: true };

    const c1 = await runApp(C, { dev: true, testDialogs: answers });
    assert.equal(await c1.page.eval('return pane.app.dev'), true);

    // Undeclared: refused with the app's name, and the test answer (permission: true) is not used.
    const undeclared = await c1.page.eval(`${settle} return await settle(pane.notify({ title: 'Hi' }));`);
    assert.equal(undeclared.code, 'permission');
    assert.match(undeclared.message, /Host Test C did not ask to show notifications\. Add "notifications" to "permissions" in pane\.json\./);
    assert.ok(!fs.existsSync(cPermissions), 'nothing was asked or stored for an undeclared permission');
    ok(`an undeclared permission is refused without a prompt (${undeclared.code}: ${undeclared.message})`);

    // dialog.open -> fs.read: handles, never paths.
    const picked = await c1.page.eval(`
      const files = await pane.dialog.open({ filters: [{ name: 'Text', extensions: ['txt'] }] });
      window.__file = files[0];
      return { files, text: await pane.fs.read(files[0]), bytes: Array.from(await pane.fs.read(files[0], { as: 'bytes' })) };`);
    assert.equal(picked.files.length, 1);
    assert.match(picked.files[0].handle, /^[0-9a-f]{32}$/);
    assert.equal(picked.files[0].name, 'in.txt');
    assert.ok(!JSON.stringify(picked.files).includes(picks), 'the page never sees the folder');
    assert.equal(picked.text, 'héllo from in.txt');
    assert.deepEqual(picked.bytes, [...Buffer.from('héllo from in.txt')]);
    assert.deepEqual(JSON.parse(fs.readFileSync(cPermissions, 'utf8')), { files: true });
    ok(`pane.dialog.open (test answer) -> handle ${picked.files[0].handle.slice(0, 8)}... named in.txt; pane.fs.read gives its text and bytes; files:true is stored`);

    // A forged handle (and a tampered real one) is refused; nothing else becomes readable.
    const forged = await c1.page.eval(`
      ${settle}
      const real = window.__file;
      const flip = real.handle.slice(0, -1) + (real.handle.endsWith('0') ? '1' : '0');
      return {
        made: await settle(pane.fs.read({ handle: '00000000000000000000000000000000', name: 'in.txt' })),
        tampered: await settle(pane.fs.read({ handle: flip, name: real.name })),
        path: await settle(pane.fs.read({ path: ${JSON.stringify(inFile)} })),
        string: await settle(pane.fs.read(${JSON.stringify(inFile)})),
        write: await settle(pane.fs.write({ handle: '11111111111111111111111111111111', name: 'x' }, 'x')),
        reveal: await settle(pane.shell.showItemInFolder({ handle: '22222222222222222222222222222222', name: 'x' })),
      };`);
    for (const [what, r] of Object.entries(forged)) assert.equal(r.code, 'invalid', `${what}: ${JSON.stringify(r)}`);
    ok('a forged handle, a tampered handle and a bare path are refused with invalid (read, write and showItemInFolder)');

    // dialog.save -> fs.write: text and bytes, atomically.
    await c1.page.eval(`const f = await pane.dialog.save({ defaultName: 'out.txt' }); window.__out = f; await pane.fs.write(f, 'saved text'); return f.name;`);
    assert.equal(fs.readFileSync(outFile, 'utf8'), 'saved text');
    await c1.page.eval(`await pane.fs.write(window.__out, new Uint8Array([1, 2, 3])); return true;`);
    assert.deepEqual([...fs.readFileSync(outFile)], [1, 2, 3]);
    assert.deepEqual(fs.readdirSync(picks).sort(), ['drop.txt', 'in.txt', 'out.txt'], 'no temporary file is left beside the written file');
    ok('pane.dialog.save -> pane.fs.write wrote text, then bytes, with no temporary file left behind');

    // The message hook (the existing PANE_HOST_TEST_DIALOGS semantics), and bad button numbers.
    const msgs = await c1.page.eval(`
      ${settle}
      return { confirm: await pane.dialog.confirm('Delete it?'), message: await pane.dialog.message({ message: 'Pick', buttons: ['A', 'B', 'C'] }),
        badDefault: await settle(pane.dialog.message({ message: 'x', buttons: ['A', 'B'], defaultId: 5 })),
        badCancel: await settle(pane.dialog.message({ message: 'x', buttons: ['A', 'B'], cancelId: '1' })) };`);
    assert.equal(msgs.confirm, false);
    assert.equal(msgs.message, 1);
    assert.equal(msgs.badDefault.code, 'invalid');
    assert.equal(msgs.badCancel.code, 'invalid');
    ok('dialog answers come from PANE_HOST_TEST_DIALOGS for a dev app; defaultId/cancelId that are not button numbers are refused');

    // showItemInFolder takes a handle and goes to the (test-recorded) Finder hand-off.
    assert.equal(await c1.page.eval('return await pane.shell.showItemInFolder(window.__file)'), true);
    await waitFor(() => fs.readFileSync(openLog, 'utf8').includes(`reveal:${inFile}`), 'showItemInFolder to reach the open log', 5000);
    ok(`pane.shell.showItemInFolder(handle) reveals ${inFile}`);

    // Menus: merged into the standard ones; clicks come back as pane:menu; page ids cannot reach host items.
    await c1.page.eval(`
      window.__menuIds = [];
      pane.menu.onClick((id) => window.__menuIds.push(id));
      window.__marker = 'kept';
      return await pane.menu.set([
        { label: 'File', items: [{ label: 'Export…', id: 'export' }] },
        { label: 'Tools', items: [{ label: 'Run', id: 'run', shortcut: 'CmdOrCtrl+Shift+R' }, { label: 'Spoof', id: 'pane:reload' }] },
        { label: 'Help', items: [{ label: 'Docs', id: 'docs' }] },
      ]);`);
    const dump = (await c1.page.request({ menuDump: true })).value;
    const menuTitles = dump.slice(1).map((m) => m.title);
    assert.deepEqual(menuTitles, ['File', 'Edit', 'View', 'Tools', 'Develop', 'Window', 'Help']);
    const itemTitles = (name) => dump.find((m) => m.title === name).items.map((i) => i.title);
    assert.deepEqual(itemTitles('File').slice(0, 1), ['Export…']);
    console.log('info  File menu:', JSON.stringify(itemTitles('File')));
    assert.ok(itemTitles('File').indexOf('Export\u2026') < itemTitles('File').indexOf('Close Window'));
    assert.deepEqual(itemTitles('Tools'), ['Run', 'Spoof']);
    assert.ok(itemTitles('Edit').includes('Copy') && itemTitles('Edit').includes('Paste'), 'the standard Edit menu is still there');
    assert.deepEqual(itemTitles('Help'), ['Docs']);
    ok(`pane.menu.set merged into the standard menus (${menuTitles.join(', ')}); Export… comes first in File, before Close Window`);
    assert.equal((await c1.page.request({ menuPerform: ['Tools', 'Run'] })).value, true);
    await waitFor(async () => JSON.stringify(await c1.page.eval('return window.__menuIds')) === '["run"]', 'the menu click to reach the page', 5000);
    assert.equal((await c1.page.request({ menuPerform: ['Tools', 'Spoof'] })).value, true);
    await waitFor(async () => (await c1.page.eval('return window.__menuIds.length')) === 2, 'the spoofed id to be delivered as a page id', 5000);
    assert.deepEqual(await c1.page.eval('return window.__menuIds'), ['run', 'pane:reload']);
    assert.equal(await c1.page.eval('return window.__marker'), 'kept', 'a page item named pane:reload did not reload the page');
    ok('clicking a menu item delivers its id to pane.menu.onClick; an item the page named "pane:reload" is just that id and does not trigger the host’s Reload');
    const badMenu = await c1.page.eval(`${settle} return await settle(pane.menu.set([{ label: 'X', items: [{ label: 'Bad', id: 'b', shortcut: 'Hyper+Q' }] }]));`);
    assert.equal(badMenu.code, 'invalid');
    assert.equal((await c1.page.request({ menuPerform: ['Develop', 'Reload'] })).value, true);
    await waitFor(async () => { try { return (await c1.page.eval('return window.__marker === undefined && window.appLoaded === true')); } catch { return false; } }, 'Develop > Reload to reload the page', 10000);
    ok('Develop > Reload (the host’s own item) reloads the page; a bad shortcut in pane.menu.set is refused');

    // Drops: files dropped on one window arrive as handles in that window only.
    assert.equal(await c1.page.eval(`return await pane.window.open('index.html', { key: 'w2' })`), 2);
    await waitFor(async () => (await c1.page.request({ window: 2, eval: 'return document.readyState === "complete" && typeof pane === "object"' })).value === true, "C's second window", 15000);
    const watchDrops = 'window.__drops = []; pane.onDrop((files) => window.__drops.push(files)); return true;';
    await c1.page.request({ window: 1, eval: watchDrops });
    await c1.page.request({ window: 2, eval: watchDrops });
    assert.equal((await c1.page.request({ drop: [dropFile], window: 1 })).value, true);
    await waitFor(async () => (await c1.page.request({ window: 1, eval: 'return window.__drops.length' })).value === 1, 'the drop to reach window 1', 10000);
    await sleep(700);
    assert.equal((await c1.page.request({ window: 2, eval: 'return window.__drops.length' })).value, 0, 'window 2 did not get window 1’s drop');
    const dropped = (await c1.page.request({ window: 1, eval: 'return window.__drops[0]' })).value;
    assert.equal(dropped.length, 1);
    assert.equal(dropped[0].name, 'drop.txt');
    assert.ok(!JSON.stringify(dropped).includes(picks));
    assert.equal((await c1.page.request({ window: 1, eval: `return await pane.fs.read(window.__drops[0][0])` })).value, 'dropped');
    // The handle belongs to the app, not to the window; it is not a path the page can guess.
    ok('a drop on window 1 arrives there as pane:drop with a handle (name drop.txt) that pane.fs can read; window 2 heard nothing');
    await c1.page.request({ window: 2, eval: 'setTimeout(() => pane.window.close(), 0); return true;' });
    await waitFor(async () => (await c1.page.request({ windowCount: true })).value === 1, "C's second window to close", 10000);

    // Window commands and the capture APIs on a page that is not a secure context.
    assert.equal(await c1.page.eval('return await pane.window.toggleMaximize()'), true);
    assert.equal(await c1.page.eval('return await pane.window.toggleMaximize()'), true);
    const web = await c1.page.eval(`return { secure: window.isSecureContext, geolocation: typeof navigator.geolocation, media: typeof navigator.mediaDevices };`);
    console.log(`info  C's page: ${JSON.stringify(web)}`);
    if (web.media === 'object') {
      const capture = await c1.page.eval(`
        try { await navigator.mediaDevices.getUserMedia({ video: true }); return 'granted'; } catch (e) { return e.name; }`);
      assert.equal(capture, 'NotAllowedError', 'outside an app launcher camera capture is refused, not granted or crashed');
      ok(`getUserMedia({video}) answers NotAllowedError in the bare host (the host's own origin check and the launcher check run before any prompt)`);
    } else {
      console.log('skip  getUserMedia: navigator.mediaDevices is not available on pane-app:// pages');
    }
    c1.page.close();
    await quit(c1.child);

    // Relaunch: the answer was remembered, so the open call needs no prompt (the test answer is now "no").
    const c2 = await runApp(C, { dev: true, testDialogs: { ...answers, permission: false } });
    const reopened = await c2.page.eval(`const f = await pane.dialog.open(); return f.map((x) => x.name);`);
    assert.deepEqual(reopened, ['in.txt']);
    ok('after a relaunch the granted permission is remembered: pane.dialog.open needs no prompt (the test answer is "no" and was not asked)');
    if (web.geolocation === 'object') {
      const geo = await c2.page.eval(`
        return await new Promise((resolve) => navigator.geolocation.getCurrentPosition(() => resolve('position'), (e) => resolve('error ' + e.code)));`);
      assert.equal(geo, 'error 1');
      assert.deepEqual(JSON.parse(fs.readFileSync(cPermissions, 'utf8')), { files: true, geolocation: false });
      ok('navigator.geolocation asks the host first: the test answer "no" gives error 1 (PERMISSION_DENIED) and geolocation:false is stored');
    } else {
      console.log('skip  navigator.geolocation is not available on pane-app:// pages');
    }
    c2.page.close();
    await quit(c2.child);

    // A damaged permissions.json fails (it never grants) and is left as it was.
    fs.writeFileSync(cPermissions, 'not json at all');
    const c3 = await runApp(C, { dev: true, testDialogs: answers });
    const broken = await c3.page.eval(`${settle} return await settle(pane.dialog.open());`);
    assert.equal(broken.code, 'failed');
    assert.match(broken.message, /saved permissions of Host Test C could not be read/);
    assert.equal(fs.readFileSync(cPermissions, 'utf8'), 'not json at all');
    ok(`a damaged permissions.json fails (${broken.code}) and is neither granted nor overwritten`);
    c3.page.close();
    await quit(c3.child);

    // ---- app D: notifications; the bare binary has no bundle, so delivery fails clearly ----
    const d = await runApp(D, { dev: true, testDialogs: { permission: true } });
    const note = await d.page.eval(`${settle} return { ok: await settle(pane.notify({ title: 'Hi', body: 'There' })), bad: await settle(pane.notify({})) };`);
    assert.equal(note.ok.code, 'failed');
    assert.match(note.ok.message, /Notifications work in installed apps/);
    assert.equal(note.bad.code, 'invalid');
    assert.deepEqual(JSON.parse(fs.readFileSync(path.join(home, 'data', D.id, 'permissions.json'), 'utf8')), { notifications: true });
    ok(`pane.notify without a launcher bundle does not crash: ${note.ok.code}: ${note.ok.message}`);
    // Geolocation from a same-origin frame's realm (no page-side wrapper there) must not yield
    // a position for an app that did not declare it: the native hook denies.
    const frameGeo = await d.page.eval(`
      const f = document.body.appendChild(document.createElement('iframe'));
      const w = f.contentWindow;
      return await new Promise((resolve) => {
        const timer = setTimeout(() => resolve('no answer'), 8000);
        try {
          w.Geolocation.prototype.getCurrentPosition.call(navigator.geolocation,
            () => { clearTimeout(timer); resolve('position'); },
            (e) => { clearTimeout(timer); resolve('error ' + e.code); });
        } catch (e) { clearTimeout(timer); resolve('threw ' + e.name); }
      });`);
    assert.notEqual(frameGeo, 'position');
    console.log(`info  iframe-realm geolocation call on an app without "geolocation": ${frameGeo}`);
    ok(`geolocation called through an iframe realm (bypassing the page wrapper) yields no position for an app without "geolocation" (${frameGeo})`);
    d.page.close();
    await quit(d.child);

    // Each app has its own WebKit data store folder, named by its identifier.
    const storeRoot = path.join(os.homedir(), 'Library', 'WebKit', 'pane-host', 'WebsiteDataStore');
    for (const app of [A, B, C, D]) {
      const dir = path.join(storeRoot, dataStoreUuid(app.key));
      stores.push(dir);
      assert.ok(fs.existsSync(dir), `data store for ${app.id} at ${dir}`);
    }
    ok(`each app has its own data store (${stores.map((s) => path.basename(s)).join(', ')})`);

    console.log('\nhost window: all checks passed');
  } finally {
    for (const c of children) if (c.exitCode === null && c.signalCode === null) c.kill('SIGKILL');
    for (const s of servers) s.close();
    await sleep(300);
    for (const s of stores) fs.rmSync(s, { recursive: true, force: true });
    fs.rmSync(work, { recursive: true, force: true });
  }
}

main().then(() => process.exit(0), (err) => {
  console.error(err);
  process.exit(1);
});
