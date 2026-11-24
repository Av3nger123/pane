//! `pane.secrets`: text in the macOS Keychain as generic passwords. Service
//! `dev.pane.app.<id>`, account = the name the app chose, so apps cannot see each other's
//! secrets by name.

use serde_json::Value;

use super::{arity, string_arg, AppContext, BridgeError, BridgeResult};

const MAX_VALUE_BYTES: usize = 64 * 1024;

/// The Keychain service name for an app.
pub fn service_name(app_id: &str) -> String {
    format!("dev.pane.app.{app_id}")
}

fn check_name(args: &[Value], i: usize) -> Result<&str, BridgeError> {
    let name = string_arg(args, i, "The name", 1000)?;
    let ok = !name.is_empty() && name.len() <= 200 && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'));
    if !ok {
        return Err(BridgeError::invalid(format!(
            "\"{}\" is not a valid name. Use letters, digits and . _ : - (up to 200 characters).",
            name.chars().take(50).collect::<String>()
        )));
    }
    Ok(name)
}

#[cfg(target_os = "macos")]
mod keychain {
    use security_framework::base::Error;
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

    use super::BridgeError;

    const NOT_FOUND: i32 = -25300; // errSecItemNotFound

    fn fail(what: &str, e: Error) -> BridgeError {
        BridgeError::failed(format!("The Keychain could not {what} this secret: {} (code {}).", e.message().unwrap_or_default(), e.code()))
    }

    pub fn get(service: &str, name: &str) -> Result<Option<String>, BridgeError> {
        match get_generic_password(service, name) {
            Ok(bytes) => String::from_utf8(bytes)
                .map(Some)
                .map_err(|_| BridgeError::failed("The stored secret is not text.")),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(fail("read", e)),
        }
    }

    pub fn set(service: &str, name: &str, value: &str) -> Result<(), BridgeError> {
        set_generic_password(service, name, value.as_bytes()).map_err(|e| fail("save", e))
    }

    pub fn delete(service: &str, name: &str) -> Result<(), BridgeError> {
        match delete_generic_password(service, name) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == NOT_FOUND => Ok(()),
            Err(e) => Err(fail("delete", e)),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod keychain {
    use super::BridgeError;

    fn off() -> BridgeError {
        BridgeError::failed("Secure storage is not available on this computer, so pane.secrets is turned off.")
    }
    pub fn get(_: &str, _: &str) -> Result<Option<String>, BridgeError> {
        Err(off())
    }
    pub fn set(_: &str, _: &str, _: &str) -> Result<(), BridgeError> {
        Err(off())
    }
    pub fn delete(_: &str, _: &str) -> Result<(), BridgeError> {
        Err(off())
    }
}

/// `null` when there is no secret with this name.
pub fn get(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 1, 1, "pane.secrets.get(name)")?;
    let name = check_name(args, 0)?;
    Ok(keychain::get(&service_name(app.id()), name)?.map_or(Value::Null, Value::String))
}

pub fn set(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 2, 2, "pane.secrets.set(name, value)")?;
    let name = check_name(args, 0)?;
    let value = match &args[1] {
        Value::String(s) if s.len() <= MAX_VALUE_BYTES => s,
        _ => return Err(BridgeError::invalid("A secret must be text, up to 64 KB.")),
    };
    keychain::set(&service_name(app.id()), name, value)?;
    Ok(Value::Bool(true))
}

pub fn delete(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 1, 1, "pane.secrets.delete(name)")?;
    let name = check_name(args, 0)?;
    keychain::delete(&service_name(app.id()), name)?;
    Ok(Value::Bool(true))
}
