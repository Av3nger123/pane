//! Binds a publisher to a domain they control: the domain must list the app's signing key
//! at `https://<domain>/.well-known/pane.json`.

use serde::Deserialize;
use url::Url;

use crate::net::{self, NetError};
use crate::signature::Signer;

/// The domain document may be at most 64 KB.
pub const MAX_DOC_BYTES: usize = 64 * 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DomainError {
    #[error("Could not check {domain}: {reason}")]
    Unreachable { domain: String, reason: String },
    #[error("{domain} does not list this app's signing key, so Pane cannot confirm the publisher.")]
    NotListed { domain: String },
    #[error("{domain} does not list the app \"{app_id}\".")]
    AppNotListed { domain: String, app_id: String },
    #[error("The publisher file on {domain} is not in a form Pane understands.")]
    Malformed { domain: String },
}

#[derive(Deserialize)]
struct DomainDoc {
    format: u32,
    keys: Vec<String>,
    apps: Option<Vec<String>>,
}

/// Checks a fetched `pane.json`. The error messages name `domain` as "this domain" here;
/// [`verify_publisher`] fills in the real name.
pub fn check_domain_doc(doc: &str, key_sha256_hex: &str, app_id: &str) -> Result<(), DomainError> {
    check_named("this domain", doc, key_sha256_hex, app_id)
}

fn check_named(domain: &str, doc: &str, key_sha256_hex: &str, app_id: &str) -> Result<(), DomainError> {
    let malformed = || DomainError::Malformed { domain: domain.to_string() };
    let parsed: DomainDoc = serde_json::from_str(doc).map_err(|_| malformed())?;
    if parsed.format != 1 {
        return Err(malformed());
    }
    if !parsed.keys.iter().any(|k| k.eq_ignore_ascii_case(key_sha256_hex)) {
        return Err(DomainError::NotListed { domain: domain.to_string() });
    }
    if let Some(apps) = &parsed.apps {
        if !apps.iter().any(|a| a == app_id) {
            return Err(DomainError::AppNotListed { domain: domain.to_string(), app_id: app_id.to_string() });
        }
    }
    Ok(())
}

pub fn verify_publisher(domain: &str, signer: &Signer, app_id: &str) -> Result<(), DomainError> {
    verify_publisher_with(domain, signer, app_id, net::allow_localhost_from_env())
}

/// Like [`verify_publisher`], with the localhost switch passed in. With it on, a domain of the
/// form `localhost:<port>` or `127.0.0.1:<port>` is fetched over plain http.
pub fn verify_publisher_with(
    domain: &str,
    signer: &Signer,
    app_id: &str,
    allow_localhost: bool,
) -> Result<(), DomainError> {
    let unreachable = |reason: String| DomainError::Unreachable { domain: domain.to_string(), reason };
    let invalid = || DomainError::Malformed { domain: domain.to_string() };
    let local = allow_localhost && valid_local_domain(domain);
    if !local && !valid_dns_domain(domain) {
        return Err(invalid());
    }
    let scheme = if local { "http" } else { "https" };
    let url = Url::parse(&format!("{scheme}://{domain}/.well-known/pane.json")).map_err(|_| invalid())?;
    let host_part = domain.split(':').next().unwrap_or("");
    if url.host_str() != Some(host_part)
        || url.path() != "/.well-known/pane.json"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid());
    }
    let bytes = net::fetch_with(&url, MAX_DOC_BYTES, allow_localhost).map_err(|e: NetError| unreachable(e.to_string()))?;
    let text = String::from_utf8(bytes).map_err(|_| DomainError::Malformed { domain: domain.to_string() })?;
    check_named(domain, &text, &signer.key_sha256_hex, app_id)
}

/// Production domains: lowercase DNS labels only, at least two, no port.
fn valid_dns_domain(d: &str) -> bool {
    let labels: Vec<&str> = d.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| {
            !l.is_empty()
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Dev only: `localhost:<port>` or `127.0.0.1:<port>`.
fn valid_local_domain(d: &str) -> bool {
    match d.split_once(':') {
        Some((h, port)) => {
            (h == "localhost" || h == "127.0.0.1")
                && !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok()
        }
        None => false,
    }
}
