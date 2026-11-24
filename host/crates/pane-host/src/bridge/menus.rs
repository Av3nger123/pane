//! `pane.menu.set` and `pane.menu.popup`: the checks (a port of `normalizeMenu` in
//! src/core/validate.js). The menus themselves are built on the main thread (`menu_bar.rs`).
//!
//! Menu items need no permission: they only show choices the app's own page made, and a
//! click comes back as an id the page chose. The host namespaces those ids (`app:<id>`)
//! so they cannot be mistaken for the standard items' ids.

use serde_json::Value;

use super::{arity, AppContext, BridgeError, BridgeResult};

const MAX_ITEMS: usize = 300;
const MAX_DEPTH: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuNode {
    Separator,
    Item(MenuItem),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItem {
    pub label: String,
    /// The page's id for it (never the namespaced one).
    pub id: Option<String>,
    pub shortcut: Option<String>,
    pub enabled: bool,
    pub checked: Option<bool>,
    pub items: Option<Vec<MenuNode>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppMenu {
    pub label: String,
    pub items: Vec<MenuNode>,
}

const MODIFIERS: &[&str] = &["cmdorctrl", "commandorcontrol", "cmd", "command", "ctrl", "control", "alt", "option", "altgr", "shift", "super", "meta"];
const NAMED_KEYS: &[&str] = &[
    "plus", "space", "tab", "capslock", "numlock", "scrolllock", "backspace", "delete", "insert", "return", "enter", "up", "down", "left", "right", "home",
    "end", "pageup", "pagedown", "escape", "esc", "printscreen", "volumeup", "volumedown", "volumemute", "medianexttrack", "mediaprevioustrack", "mediastop",
    "mediaplaypause",
];

/// "CmdOrCtrl+Shift+N", "Alt+F4", "F5".
pub fn check_shortcut(text: &str) -> Result<(), BridgeError> {
    let bad = |why: &str| BridgeError::invalid(format!("\"{text}\" {why}"));
    if text.is_empty() || text.chars().count() > 60 {
        return Err(bad("is not a keyboard shortcut."));
    }
    let mut parts: Vec<&str> = text.split('+').collect();
    // "CmdOrCtrl++" means the plus key.
    let key = if text.ends_with("++") {
        parts.truncate(parts.len() - 2);
        "plus"
    } else {
        parts.pop().unwrap_or("")
    };
    if !parts.iter().all(|p| MODIFIERS.contains(&p.to_lowercase().as_str())) {
        return Err(bad("has an unknown modifier. Use CmdOrCtrl, Shift, Alt, Ctrl."));
    }
    let k = key.to_lowercase();
    let function_key = k.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=24).contains(&n)) && !k.starts_with("f0");
    let single = k.chars().count() == 1 && (k.chars().all(|c| c.is_ascii_alphanumeric()) || "`-=[]\\;',./~!@#$%^&*()_:<>?\"{}|".contains(k.as_str()));
    let named = NAMED_KEYS.contains(&k.as_str());
    if function_key || single || named {
        Ok(())
    } else {
        Err(bad("ends in an unknown key."))
    }
}

fn walk(list: &Value, depth: usize, where_: &str, what: &str, count: &mut usize) -> Result<Vec<MenuNode>, BridgeError> {
    let Value::Array(list) = list else { return Err(BridgeError::invalid(format!("{where_} must be a list of items."))) };
    if depth > MAX_DEPTH {
        return Err(BridgeError::invalid(format!("{what} is nested too deeply (at most {MAX_DEPTH} levels).")));
    }
    list.iter()
        .enumerate()
        .map(|(i, item)| {
            *count += 1;
            if *count > MAX_ITEMS {
                return Err(BridgeError::invalid(format!("{what} has more than {MAX_ITEMS} items.")));
            }
            let at = format!("{where_} item {}", i + 1);
            let Value::Object(m) = item else { return Err(BridgeError::invalid(format!("{at} must be an object."))) };
            if m.get("type").and_then(Value::as_str) == Some("separator") {
                return Ok(MenuNode::Separator);
            }
            let label = match m.get("label") {
                Some(Value::String(l)) if !l.trim().is_empty() && l.chars().count() <= 80 && !l.chars().any(char::is_control) => l.clone(),
                _ => return Err(BridgeError::invalid(format!("{at} needs a \"label\" (1 to 80 characters)."))),
            };
            let id = match m.get("id") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if !s.is_empty() && s.chars().count() <= 100 => Some(s.clone()),
                Some(_) => return Err(BridgeError::invalid(format!("{at} (\"{label}\"): \"id\" must be a short string."))),
            };
            let shortcut = match m.get("shortcut") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => {
                    check_shortcut(s)?;
                    Some(s.clone())
                }
                Some(_) => return Err(BridgeError::invalid(format!("{at} (\"{label}\"): \"shortcut\" must be text."))),
            };
            let flag = |key: &str| match m.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::Bool(b)) => Ok(Some(*b)),
                Some(_) => Err(BridgeError::invalid(format!("{at} (\"{label}\"): \"{key}\" must be true or false."))),
            };
            let enabled = flag("enabled")?.unwrap_or(true);
            let checked = flag("checked")?;
            let items = match m.get("items") {
                None | Some(Value::Null) => None,
                Some(sub) => Some(walk(sub, depth + 1, &format!("\"{label}\""), what, count)?),
            };
            if items.is_none() && id.is_none() {
                return Err(BridgeError::invalid(format!("{at} (\"{label}\") needs an \"id\" so its clicks can be told apart.")));
            }
            Ok(MenuNode::Item(MenuItem { label, id, shortcut, enabled, checked, items }))
        })
        .collect()
}

pub fn parse_items(items: &Value, what: &str) -> Result<Vec<MenuNode>, BridgeError> {
    walk(items, 1, what, what, &mut 0)
}

/// `[{label: "File", items: [...]}, ...]`.
pub fn parse_menus(menus: &Value) -> Result<Vec<AppMenu>, BridgeError> {
    if !menus.is_array() {
        return Err(BridgeError::invalid("pane.menu.set() needs a list of menus, like [{ label: \"File\", items: [...] }]."));
    }
    let nodes = parse_items(menus, "The app menu")?;
    nodes
        .into_iter()
        .map(|n| match n {
            MenuNode::Item(MenuItem { label, items: Some(items), .. }) => Ok(AppMenu { label, items }),
            MenuNode::Item(MenuItem { label, .. }) => Err(BridgeError::invalid(format!("The app menu \"{label}\" needs \"items\"."))),
            MenuNode::Separator => Err(BridgeError::invalid("The app menu cannot hold a separator at the top.")),
        })
        .collect()
}

pub fn set(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 1, 1, "pane.menu.set(menus)")?;
    app.ui.set_menus(parse_menus(&args[0])?)?;
    Ok(Value::Bool(true))
}

/// `popup(items, {x, y})` -> the clicked item's id, or `null`.
pub fn popup(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 1, 2, "pane.menu.popup(items, position)")?;
    let items = parse_items(&args[0], "The context menu")?;
    let at = match args.get(1) {
        None | Some(Value::Null) => None,
        Some(Value::Object(m)) => {
            let coord = |k: &str| match m.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v.as_f64().filter(|n| n.is_finite() && n.abs() < 100_000.0).map(Some).ok_or_else(|| BridgeError::invalid(format!("\"{k}\" must be a number."))),
            };
            match (coord("x")?, coord("y")?) {
                (Some(x), Some(y)) => Some((x, y)),
                (None, None) => None,
                _ => return Err(BridgeError::invalid("Give both \"x\" and \"y\", or neither.")),
            }
        }
        Some(_) => return Err(BridgeError::invalid("The position must be an object like { x, y }.")),
    };
    Ok(match app.ui.popup_menu(items, at)? {
        Some(id) => Value::String(id),
        None => Value::Null,
    })
}
