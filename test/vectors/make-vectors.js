'use strict';
// Generates the signature test vectors the Rust host verifies
// (host/crates/pane-core/tests/vectors). Deterministic: Ed25519 signatures are
// deterministic and the key is committed, so re-running leaves no git diff.

const fs = require('fs');
const path = require('path');
const { signApp, fingerprint } = require('../../src/core/app-signature');
const crypto = require('crypto');
const { appKey } = require('../../src/core/app-key');

const OUT = path.join(__dirname, '..', '..', 'host', 'crates', 'pane-core', 'tests', 'vectors');
const privatePem = fs.readFileSync(path.join(__dirname, 'test-key.pem'), 'utf8');
const ID = 'com.vectors.app';
const PUBLISHER = { name: 'Vector Test', domain: 'vectors.example' };

const manifest = (version) => `${JSON.stringify({
  id: ID, name: 'Vector App', version, start: 'index.html', publisher: PUBLISHER, connect: [],
}, null, 2)}\n`;

function bundle(name, { version = '0.1.0', sign = true } = {}) {
  const dir = path.join(OUT, name);
  fs.mkdirSync(path.join(dir, 'assets'), { recursive: true });
  fs.writeFileSync(path.join(dir, 'pane.json'), manifest(version));
  fs.writeFileSync(path.join(dir, 'index.html'), '<!doctype html>\n<script src="app.js"></script>\n');
  fs.writeFileSync(path.join(dir, 'app.js'), 'document.title = "vector";\n');
  fs.writeFileSync(path.join(dir, 'assets', 'data.txt'), 'data\n');
  if (sign) signApp(dir, { id: ID, version: '0.1.0', publisher: PUBLISHER.name }, privatePem);
  return dir;
}

fs.rmSync(OUT, { recursive: true, force: true });
fs.mkdirSync(OUT, { recursive: true });

bundle('good');
const tampered = bundle('tampered-file');
fs.writeFileSync(path.join(tampered, 'app.js'), 'document.title = "evil";\n');
const added = bundle('added-file');
fs.writeFileSync(path.join(added, 'extra.js'), 'x\n');
const missing = bundle('missing-file');
fs.rmSync(path.join(missing, 'assets', 'data.txt'));
// Signed as 0.1.0 while its manifest says 0.2.0.
bundle('wrong-version', { version: '0.2.0', sign: false });
signApp(path.join(OUT, 'wrong-version'), { id: ID, version: '0.1.0', publisher: PUBLISHER.name }, privatePem);
bundle('unsigned', { sign: false });

const spki = crypto.createPublicKey(privatePem).export({ type: 'spki', format: 'der' });
fs.writeFileSync(path.join(OUT, 'expected.json'), `${JSON.stringify({
  id: ID,
  version: '0.1.0',
  fingerprint: fingerprint(privatePem),
  appKey: appKey(PUBLISHER.domain, ID),
  keySha256Hex: crypto.createHash('sha256').update(spki).digest('hex'),
}, null, 2)}\n`);
