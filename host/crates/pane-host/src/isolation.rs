//! Each app's own web data store (cookies, localStorage, IndexedDB, cache): the identifier
//! is the first 16 bytes of SHA-256("pane-store:" ‖ app key), used as a UUID.

use sha2::{Digest, Sha256};

pub fn data_store_id(app_key: &str) -> [u8; 16] {
    let digest = Sha256::new().chain_update(b"pane-store:").chain_update(app_key.as_bytes()).finalize();
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    id
}

/// Upper-case 8-4-4-4-12, as `NSUUID` prints it (and as WebKit names the store's folder).
pub fn uuid_string(id: &[u8; 16]) -> String {
    let h: String = id.iter().map(|b| format!("{b:02X}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}
