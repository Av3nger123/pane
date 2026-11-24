//! The one way the host fetches things over the network.
//!
//! Rules: https only (plain http to localhost only when `PANE_HOST_ALLOW_LOCALHOST=1`),
//! at most 5 redirects and only to the same scheme, host and port, 15 second timeout,
//! and a hard cap on how many bytes are read.

use std::io::Read;
use std::time::Duration;

use url::Url;

const MAX_REDIRECTS: usize = 5;
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("{0} is not a safe address. Pane only loads https addresses.")]
    InsecureUrl(String),
    #[error("The server sent Pane to a different address ({0}), which is not allowed.")]
    CrossHostRedirect(String),
    #[error("The server redirected too many times.")]
    TooManyRedirects,
    #[error("The server sent more than {0} bytes, which is too much.")]
    TooLarge(usize),
    #[error("The server answered with an error ({0}).")]
    Status(u16),
    #[error("Could not reach the server: {0}")]
    Connection(String),
}

/// True when the environment allows plain http to localhost (tests and `pane dev`).
pub fn allow_localhost_from_env() -> bool {
    std::env::var("PANE_HOST_ALLOW_LOCALHOST").map(|v| v == "1").unwrap_or(false)
}

pub fn fetch(url: &Url, max_bytes: usize) -> Result<Vec<u8>, NetError> {
    fetch_with(url, max_bytes, allow_localhost_from_env())
}

fn is_local_host(url: &Url) -> bool {
    matches!(url.host_str(), Some("localhost") | Some("127.0.0.1"))
}

fn check_scheme(url: &Url, allow_localhost: bool) -> Result<(), NetError> {
    match url.scheme() {
        "https" => Ok(()),
        "http" if allow_localhost && is_local_host(url) => Ok(()),
        _ => Err(NetError::InsecureUrl(url.to_string())),
    }
}

pub fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Follows redirects (same origin only) and returns the final successful response.
fn get_response(url: &Url, allow_localhost: bool) -> Result<ureq::Response, NetError> {
    let agent = ureq::AgentBuilder::new().redirects(0).timeout(TIMEOUT).build();
    let mut current = url.clone();
    for _ in 0..=MAX_REDIRECTS {
        check_scheme(&current, allow_localhost)?;
        let resp = match agent.get(current.as_str()).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) if (300..400).contains(&code) => r,
            Err(ureq::Error::Status(code, _)) => return Err(NetError::Status(code)),
            Err(e) => return Err(NetError::Connection(e.to_string())),
        };
        let status = resp.status();
        if (300..400).contains(&status) {
            let location = resp.header("Location").ok_or(NetError::Status(status))?;
            let next = current
                .join(location)
                .map_err(|_| NetError::CrossHostRedirect(location.to_string()))?;
            if !same_origin(url, &next) {
                return Err(NetError::CrossHostRedirect(next.to_string()));
            }
            current = next;
            continue;
        }
        return Ok(resp);
    }
    Err(NetError::TooManyRedirects)
}

/// Like [`fetch`], with the localhost switch passed in instead of read from the environment.
pub fn fetch_with(url: &Url, max_bytes: usize, allow_localhost: bool) -> Result<Vec<u8>, NetError> {
    let resp = get_response(url, allow_localhost)?;
    let mut body = Vec::new();
    resp.into_reader()
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|e| NetError::Connection(e.to_string()))?;
    if body.len() > max_bytes {
        return Err(NetError::TooLarge(max_bytes));
    }
    Ok(body)
}

/// Streams the body into `dest` (created, truncated) without holding it in memory, stopping
/// with `TooLarge` past `max_bytes`. Returns the lowercase sha256 hex of what was written.
/// `progress` gets the fraction done when the server states a length, and 1.0 at the end.
/// The caller owns `dest` and removes it on error.
pub fn download_to_file(
    url: &Url,
    dest: &std::path::Path,
    max_bytes: u64,
    allow_localhost: bool,
    progress: &dyn Fn(f64),
) -> Result<String, NetError> {
    use sha2::{Digest, Sha256};
    use std::io::Write;

    let resp = get_response(url, allow_localhost)?;
    let total = resp.header("Content-Length").and_then(|v| v.parse::<u64>().ok()).filter(|n| *n > 0);
    if total.is_some_and(|n| n > max_bytes) {
        return Err(NetError::TooLarge(max_bytes as usize));
    }
    let io_err = |e: std::io::Error| NetError::Connection(e.to_string());
    let mut out = std::fs::File::create(dest).map_err(io_err)?;
    let mut reader = resp.into_reader().take(max_bytes + 1);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(io_err)?;
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > max_bytes {
            return Err(NetError::TooLarge(max_bytes as usize));
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(io_err)?;
        if let Some(t) = total {
            progress((done as f64 / t as f64).min(1.0));
        }
    }
    out.flush().map_err(io_err)?;
    progress(1.0);
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
