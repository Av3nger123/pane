//! An app's key and origin. Derived from the publisher's domain and the app id
//! (not the public key), so it survives key rotation and is the same on every
//! machine. SHA-256 over "pane-app-key:1" 0x00 domain 0x00 id, first 20 bytes,
//! RFC 4648 base32, lowercase, no padding: 32 characters, a valid DNS label.

use sha2::{Digest, Sha256};

const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

fn base32(bytes: &[u8]) -> String {
    let mut out = String::new();
    let (mut bits, mut value) = (0u32, 0u32);
    for &b in bytes {
        value = (value << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            out.push(ALPHABET[((value >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
        value &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(ALPHABET[((value << (5 - bits)) & 31) as usize] as char);
    }
    out
}

pub fn app_key(domain: &str, id: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"pane-app-key:1");
    h.update([0u8]);
    h.update(domain.as_bytes());
    h.update([0u8]);
    h.update(id.as_bytes());
    base32(&h.finalize()[..20])
}

pub fn app_origin(key: &str) -> String {
    format!("pane-app://{key}")
}
