//! Where the host keeps things. `PANE_HOST_HOME` overrides the default (tests, side-by-side installs).

use std::path::PathBuf;

pub fn host_home() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("PANE_HOST_HOME").filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if cfg!(target_os = "macos") {
        let h = home.ok_or("HOME is not set")?;
        Ok(h.join("Library").join("Application Support").join("Pane"))
    } else if cfg!(windows) {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).ok_or("LOCALAPPDATA is not set")?;
        Ok(base.join("Pane"))
    } else {
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| home.map(|h| h.join(".local").join("share")))
            .ok_or("HOME is not set")?;
        Ok(base.join("pane"))
    }
}
