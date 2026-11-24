'use strict';
// An app's key and origin. The key is derived from the publisher's domain and
// the app id (not the public key), so it survives key rotation and is the same
// on every machine. SHA-256 over "pane-app-key:1" 0x00 domain 0x00 id, first
// 20 bytes, RFC 4648 base32, lowercase, no padding: 32 characters, a valid DNS label.

const crypto = require('crypto');

const ALPHABET = 'abcdefghijklmnopqrstuvwxyz234567';

function base32(bytes) {
  let bits = 0;
  let value = 0;
  let out = '';
  for (const b of bytes) {
    value = (value << 8) | b;
    bits += 8;
    while (bits >= 5) {
      out += ALPHABET[(value >>> (bits - 5)) & 31];
      bits -= 5;
    }
    value &= (1 << bits) - 1;
  }
  if (bits > 0) out += ALPHABET[(value << (5 - bits)) & 31];
  return out;
}

function appKey(domain, id) {
  const hash = crypto.createHash('sha256')
    .update('pane-app-key:1').update(Buffer.from([0]))
    .update(domain, 'utf8').update(Buffer.from([0]))
    .update(id, 'utf8')
    .digest();
  return base32(hash.subarray(0, 20));
}

function appOrigin(key) {
  return `pane-app://${key}`;
}

module.exports = { appKey, appOrigin };
