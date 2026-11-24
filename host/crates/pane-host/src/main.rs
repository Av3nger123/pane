//! `pane-host`: runs installed Pane apps.
//!
//!   pane-host run <id>        open an installed app's window
//!   pane-host install <file>  (debug builds only, for tests) install a signed .paneapp

use std::process::ExitCode;

const USAGE: &str = "Usage: pane-host run <app id>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["run", id] => run(id),
        #[cfg(debug_assertions)]
        ["install", file] => install(file),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "macos")]
fn run(id: &str) -> Result<(), String> {
    pane_host::app_window::run(id)
}

#[cfg(not(target_os = "macos"))]
fn run(_id: &str) -> Result<(), String> {
    Err("pane-host runs apps on macOS only for now.".into())
}

/// Debug builds only, until the install flow lands (Task 10): installs a signed `.paneapp`
/// and prints `<id> <origin>`.
#[cfg(debug_assertions)]
fn install(file: &str) -> Result<(), String> {
    use pane_core::store::Store;
    let store = Store::open().map_err(|e| e.to_string())?;
    let pending = store.inspect(std::path::Path::new(file)).map_err(|e| e.to_string())?;
    let app = store.install(pending).map_err(|e| e.to_string())?;
    println!("{} {}", app.manifest.id, pane_core::app_origin(&app.app_key));
    Ok(())
}
