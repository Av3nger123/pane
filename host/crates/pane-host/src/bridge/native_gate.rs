//! The decision behind the native camera, microphone and geolocation hooks, kept free of
//! WebKit so it can be tested without a camera or a location service. Every native decision
//! point fails closed: deny unless this says yes.

use super::permissions::{require, Permission};
use super::AppContext;

/// `pane-app://<key>` with no port: the app's own origin.
pub fn is_own_origin(protocol: Option<&str>, host: Option<&str>, port: isize, app_key: &str) -> bool {
    protocol == Some("pane-app") && host == Some(app_key) && port == 0
}

/// Allowed only when the top-level origin and the requesting frame are both the app's own and
/// `require()` grants every wanted permission (declared in the manifest, and the person said yes).
pub fn allowed(app: &AppContext, origin_is_own: bool, frame_is_own: bool, wanted: &[Permission]) -> bool {
    origin_is_own && frame_is_own && !wanted.is_empty() && wanted.iter().all(|p| require(app, *p).is_ok())
}
