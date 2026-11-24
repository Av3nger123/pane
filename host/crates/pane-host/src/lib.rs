//! The Pane host: app windows on `pane-app://<app-key>` origins.

pub mod bridge;
pub mod csp;
pub mod protocol;
pub mod isolation;
pub mod navigation;
pub mod error_page;
#[cfg(target_os = "macos")]
pub mod app_window;
#[cfg(target_os = "macos")]
pub mod host_ui;
#[cfg(target_os = "macos")]
pub mod media_capture;
#[cfg(target_os = "macos")]
pub mod menu_bar;
#[cfg(all(debug_assertions, target_os = "macos"))]
pub mod test_hooks;
