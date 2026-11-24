//! The menu bar and context menus, with `muda`.
//!
//! tao 0.37 makes no menu of its own, so there is nothing for muda to fight with: muda owns
//! `NSApp.mainMenu`. Pane's standard menus (App, File, Edit, View, Window, Help) are always
//! there, so copy, paste, full screen and window commands work. The app's menus from
//! `pane.menu.set` merge into them as in today's runtime (src/runtime/menu.js): "File"
//! items come first in File; items for Edit, View, Window and Help go at the end of those
//! menus; other menus sit between View and Window.
//!
//! Item ids the page chose are namespaced `app:<id>` on the way in, so a page cannot name an
//! item the way a standard item (or the host's own Develop > Reload, `pane:reload`) is
//! named. Clicks arrive on muda's global handler; they go to the window in front as
//! `pane:menu`, or to a context menu that is open, which is waiting for the answer.

use std::sync::Mutex;

use muda::accelerator::Accelerator;
use muda::{CheckMenuItem, ContextMenu, IsMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tao::event_loop::EventLoopProxy;

use crate::app_window::HostEvent;
use crate::bridge::{AppMenu, BridgeError, MenuItem as PageItem, MenuNode};

const NAMESPACE: &str = "app:";
const RELOAD_ID: &str = "pane:reload";

struct Router {
    proxy: Option<EventLoopProxy<HostEvent>>,
    /// A context menu is open and waits for a click.
    popup_open: bool,
    chosen: Option<String>,
}

static ROUTER: Mutex<Router> = Mutex::new(Router { proxy: None, popup_open: false, chosen: None });

fn router() -> std::sync::MutexGuard<'static, Router> {
    ROUTER.lock().unwrap_or_else(|p| p.into_inner())
}

fn on_click(event: MenuEvent) {
    let id = event.id.0.as_str();
    let mut r = router();
    if let Some(page_id) = id.strip_prefix(NAMESPACE) {
        if r.popup_open {
            r.chosen = Some(page_id.to_string());
        } else if let Some(p) = &r.proxy {
            let _ = p.send_event(HostEvent::MenuClick(page_id.to_string()));
        }
    } else if id == RELOAD_ID {
        if let Some(p) = &r.proxy {
            let _ = p.send_event(HostEvent::ReloadFront);
        }
    }
}

fn bad(what: &str, e: impl std::fmt::Display) -> BridgeError {
    BridgeError::invalid(format!("{what}: {e}"))
}

fn accelerator(item: &PageItem) -> Result<Option<Accelerator>, BridgeError> {
    match &item.shortcut {
        None => Ok(None),
        Some(s) => s
            .parse::<Accelerator>()
            .map(Some)
            .map_err(|e| bad(&format!("The shortcut \"{s}\" on \"{}\" cannot be used", item.label), e)),
    }
}

/// A page's item as a muda item (a submenu when it has `items`).
fn convert(node: &MenuNode) -> Result<Box<dyn IsMenuItem>, BridgeError> {
    let item = match node {
        MenuNode::Separator => return Ok(Box::new(PredefinedMenuItem::separator())),
        MenuNode::Item(i) => i,
    };
    if let Some(children) = &item.items {
        let sub = Submenu::new(&item.label, item.enabled);
        for c in children {
            sub.append(&*convert(c)?).map_err(|e| bad("Could not build the menu", e))?;
        }
        return Ok(Box::new(sub));
    }
    let id = MenuId::new(format!("{NAMESPACE}{}", item.id.as_deref().unwrap_or_default()));
    let accel = accelerator(item)?;
    Ok(match item.checked {
        Some(checked) => Box::new(CheckMenuItem::with_id(id, &item.label, item.enabled, checked, accel)),
        None => Box::new(MenuItem::with_id(id, &item.label, item.enabled, accel)),
    })
}

fn append_all(menu: &Submenu, nodes: &[MenuNode]) -> Result<(), BridgeError> {
    for n in nodes {
        menu.append(&*convert(n)?).map_err(|e| bad("Could not build the menu", e))?;
    }
    Ok(())
}

fn standard_name(label: &str) -> String {
    label.replace('&', "").to_lowercase()
}

/// The menu bar of one app. Main thread only.
pub struct MenuBar {
    app_name: String,
    dev: bool,
    /// Kept alive: AppKit holds the menus, muda holds the handlers.
    current: Option<Menu>,
}

impl MenuBar {
    /// Installs the standard menus and routes clicks through `proxy`.
    pub fn install(app_name: &str, dev: bool, proxy: EventLoopProxy<HostEvent>) -> MenuBar {
        router().proxy = Some(proxy);
        MenuEvent::set_event_handler(Some(on_click));
        let mut bar = MenuBar { app_name: app_name.to_string(), dev, current: None };
        if let Err(e) = bar.set(&[]) {
            eprintln!("could not build the standard menus: {e}");
        }
        bar
    }

    /// Replaces the app's menus (an empty list leaves only the standard ones).
    pub fn set(&mut self, app_menus: &[AppMenu]) -> Result<(), BridgeError> {
        let menu = build(&self.app_name, self.dev, app_menus)?;
        menu.init_for_nsapp();
        self.current = Some(menu);
        Ok(())
    }
}

fn failed(e: muda::Error) -> BridgeError {
    BridgeError::failed(format!("Could not build the menu: {e}"))
}

fn build(app_name: &str, dev: bool, app_menus: &[AppMenu]) -> Result<Menu, BridgeError> {
    let mut own: std::collections::HashMap<String, &AppMenu> = Default::default();
    let mut extra: Vec<&AppMenu> = Vec::new();
    for m in app_menus {
        let name = standard_name(&m.label);
        if ["file", "edit", "view", "window", "help"].contains(&name.as_str()) && !own.contains_key(&name) {
            own.insert(name, m);
        } else {
            extra.push(m);
        }
    }
    let items = |name: &str| own.get(name).map(|m| m.items.as_slice()).unwrap_or(&[]);
    let label = |name: &str, default: &str| own.get(name).map(|m| m.label.clone()).unwrap_or_else(|| default.to_string());
    let sep = || PredefinedMenuItem::separator();

    let menu = Menu::new();

    let app = Submenu::new(app_name, true);
    app.append_items(&[
        &PredefinedMenuItem::about(None, None),
        &sep(),
        &PredefinedMenuItem::services(None),
        &sep(),
        &PredefinedMenuItem::hide(None),
        &PredefinedMenuItem::hide_others(None),
        &PredefinedMenuItem::show_all(None),
        &sep(),
        &PredefinedMenuItem::quit(None),
    ])
    .map_err(failed)?;
    menu.append(&app).map_err(failed)?;

    let file = Submenu::new(label("file", "File"), true);
    append_all(&file, items("file"))?;
    if !items("file").is_empty() {
        file.append(&sep()).map_err(failed)?;
    }
    file.append(&PredefinedMenuItem::close_window(None)).map_err(failed)?;
    menu.append(&file).map_err(failed)?;

    let edit = Submenu::new("Edit", true);
    edit.append_items(&[
        &PredefinedMenuItem::undo(None),
        &PredefinedMenuItem::redo(None),
        &sep(),
        &PredefinedMenuItem::cut(None),
        &PredefinedMenuItem::copy(None),
        &PredefinedMenuItem::paste(None),
        &PredefinedMenuItem::select_all(None),
    ])
    .map_err(failed)?;
    if !items("edit").is_empty() {
        edit.append(&sep()).map_err(failed)?;
        append_all(&edit, items("edit"))?;
    }
    menu.append(&edit).map_err(failed)?;

    let view = Submenu::new("View", true);
    view.append(&PredefinedMenuItem::fullscreen(None)).map_err(failed)?;
    if !items("view").is_empty() {
        view.append(&sep()).map_err(failed)?;
        append_all(&view, items("view"))?;
    }
    menu.append(&view).map_err(failed)?;

    for m in extra {
        let sub = Submenu::new(&m.label, true);
        append_all(&sub, &m.items)?;
        menu.append(&sub).map_err(failed)?;
    }

    if dev {
        let develop = Submenu::new("Develop", true);
        let reload = MenuItem::with_id(MenuId::new(RELOAD_ID), "Reload", true, "CmdOrCtrl+R".parse::<Accelerator>().ok());
        develop.append(&reload).map_err(failed)?;
        menu.append(&develop).map_err(failed)?;
    }

    let window = Submenu::new(label("window", "Window"), true);
    window
        .append_items(&[&PredefinedMenuItem::minimize(None), &PredefinedMenuItem::maximize(None), &sep(), &PredefinedMenuItem::bring_all_to_front(None)])
        .map_err(failed)?;
    if !items("window").is_empty() {
        window.append(&sep()).map_err(failed)?;
        append_all(&window, items("window"))?;
    }
    menu.append(&window).map_err(failed)?;
    window.set_as_windows_menu_for_nsapp();

    if own.contains_key("help") {
        let help = Submenu::new(label("help", "Help"), true);
        append_all(&help, items("help"))?;
        menu.append(&help).map_err(failed)?;
        help.set_as_help_menu_for_nsapp();
    }
    Ok(menu)
}

/// Shows `items` as a context menu on the view at `at` (CSS pixels from its top left, or the
/// pointer), and waits for it to close. Returns the page's id of the clicked item.
pub fn popup(items: &[MenuNode], at: Option<(f64, f64)>, view: *mut std::ffi::c_void) -> Result<Option<String>, BridgeError> {
    let menu = Menu::new();
    for n in items {
        menu.append(&*convert(n)?).map_err(failed)?;
    }
    {
        let mut r = router();
        r.popup_open = true;
        r.chosen = None;
    }
    let position = at.map(|(x, y)| muda::dpi::Position::Logical(muda::dpi::LogicalPosition::new(x, y)));
    // Safety: `view` is the window's WKWebView, alive for the whole (synchronous) call.
    unsafe {
        menu.show_context_menu_for_nsview(view as *const std::ffi::c_void, position);
    }
    let mut r = router();
    r.popup_open = false;
    Ok(r.chosen.take())
}

/// Debug builds: the main menu as `[{title, items: [titles]}]` (for end-to-end tests).
#[cfg(debug_assertions)]
pub fn dump() -> serde_json::Value {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSMenu};
    fn titles(menu: &NSMenu, depth: usize) -> Vec<serde_json::Value> {
        menu.itemArray()
            .iter()
            .map(|i| {
                let title = if i.isSeparatorItem() { "-".to_string() } else { i.title().to_string() };
                match i.submenu() {
                    Some(sub) if depth > 0 => serde_json::json!({ "title": title, "items": titles(&sub, depth - 1) }),
                    _ => serde_json::json!({ "title": title }),
                }
            })
            .collect()
    }
    let Some(mtm) = MainThreadMarker::new() else { return serde_json::Value::Null };
    match NSApplication::sharedApplication(mtm).mainMenu() {
        Some(m) => serde_json::Value::Array(titles(&m, 3)),
        None => serde_json::Value::Null,
    }
}

/// Debug builds: clicks the menu item at a path of titles (`["Tools", "Run"]`) as the
/// person would; true when found.
#[cfg(debug_assertions)]
pub fn perform(path: &[String]) -> bool {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let Some(mut menu) = NSApplication::sharedApplication(mtm).mainMenu() else { return false };
    for (n, title) in path.iter().enumerate() {
        let Some(idx) = menu.itemArray().iter().position(|i| i.title().to_string() == *title) else { return false };
        if n + 1 == path.len() {
            menu.performActionForItemAtIndex(idx as isize);
            return true;
        }
        match menu.itemAtIndex(idx as isize).and_then(|i| i.submenu()) {
            Some(sub) => menu = sub,
            None => return false,
        }
    }
    false
}
