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
function makeApp(work, { id, name, version, domain, connect }) {
  const dir = path.join(work, `src-${id}-${version}`);
  fs.mkdirSync(dir, { recursive: true });
  const publisher = { name: 'Host E2E', domain };
  fs.writeFileSync(path.join(dir, 'pane.json'), `${JSON.stringify({
    id, name, version, start: 'index.html', publisher, connect,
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
    A.key = appKey(domain, A.id);
    B.key = appKey(domain, B.id);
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
    assert.equal(await install(makeApp(work, { ...B, version: '1.0.0', domain, connect: [api] })), `${B.id} pane-app://${B.key}`);
    const aDir = path.join(home, 'apps', A.id);
    assert.ok(fs.existsSync(path.join(aDir, '1.0.0')) && fs.existsSync(path.join(aDir, '1.1.0')), 'both versions of A are on disk before launch');
    ok(`installed ${A.id} 1.0.0 and 1.1.0, and ${B.id} 1.0.0`);
    // A downloaded update for A (1.2.0), staged as Task 6's download leaves it: applied at launch.
    makeApp(work, { ...A, version: '1.2.0', domain, connect: [api] });
    fs.cpSync(path.join(work, `src-${A.id}-1.2.0`), path.join(aDir, 'staged'), { recursive: true });

    const runApp = async (app, { trustTestCa = true } = {}) => {
      const socket = path.join(work, `${app.id}.sock`);
      const runEnv = { ...env, PANE_HOST_TEST_SOCKET: socket, PANE_HOST_TEST_OPEN_LOG: openLog };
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
    await a.page.eval('document.getElementById("pane-reload").click(); return true;');
    await waitFor(async () => {
      try { return (await a.page.eval('return location.origin === "pane-app://' + A.key + '" && window.appLoaded === true')); } catch { return false; }
    }, 'the app to reload', 15000);
    assert.equal(await a.page.eval('return localStorage.getItem("who")'), 'A');
    ok(`after the WebContent process (pid ${pid}) was killed, the error page named the app and Reload brought it back`);
    a.page.close();
    await quit(a.child);

    // ---- app B: its own origin and data; run without the test CA ----
    const b = await runApp(B, { trustTestCa: false });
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
    b.page.close();
    await quit(b.child);

    // Each app has its own WebKit data store folder, named by its identifier.
    const storeRoot = path.join(os.homedir(), 'Library', 'WebKit', 'pane-host', 'WebsiteDataStore');
    for (const app of [A, B]) {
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
