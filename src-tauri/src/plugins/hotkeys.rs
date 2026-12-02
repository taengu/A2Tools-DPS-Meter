//! Global hotkeys a plugin declares (permission "hotkeys", meter 2.1.10 on).
//!
//! A plugin lists its hotkeys in its manifest:
//!
//! ```json
//! "hotkeys": [{ "id": "next-preset", "label": "Next preset", "default": "" }]
//! ```
//!
//! `label` is plain text, or by language as a plugin's `changes.json` notes
//! are (`{ "en": "Next preset", "ko": "..." }`, English required). `default`
//! is a key as Settings writes it (`Ctrl+Alt+N`), or "" for none. Declared in
//! the manifest, Settings → Keybinds lists them while the plugin's page is
//! closed, and the meter registers them at start before any page loads.
//!
//! The player's keys are kept per plugin and id (`BINDINGS_KEY`): a key, or
//! "" for one cleared; unset, the default. They are registered with the
//! meter's own keys, through the same OS paths (`platform::hotkeys`), and a
//! press reaches the plugin as `a2.on("hotkey", ({ id }) => ...)`, whether or
//! not its page is on view. The meter's own keys come first: a plugin's key
//! that one of them, or an earlier plugin's (by id, then the manifest's
//! order), already uses is not registered and shows as taken.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::app::AppState;

/// The player's keys for plugins' hotkeys, a JSON object of plugin id → (hotkey
/// id → key label; "" for none).
pub const BINDINGS_KEY: &str = "dpsMeter.pluginHotkeys";
/// The permission a plugin needs for its hotkeys.
pub const PERMISSION: &str = "hotkeys";
/// The most hotkeys one plugin may declare.
const MAX_HOTKEYS: usize = 8;
/// The longest label, in characters.
const MAX_LABEL: usize = 60;

/// A hotkey's label: plain, or by language (`en` required).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Label {
    Plain(String),
    ByLanguage(BTreeMap<String, String>),
}

impl Label {
    /// In `lang`, else English, else the first given.
    pub fn text(&self, lang: &str) -> &str {
        match self {
            Label::Plain(s) => s,
            Label::ByLanguage(by) => by
                .get(lang)
                .or_else(|| by.get("en"))
                .or_else(|| by.values().next())
                .map(String::as_str)
                .unwrap_or(""),
        }
    }
}

/// One hotkey as the manifest declares it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HotkeySpec {
    pub id: String,
    pub label: Label,
    #[serde(default)]
    pub default: String,
}

/// Check a manifest's hotkeys: each with an id of lowercase letters, digits
/// and '-' (at most 40), once; a label of 1 to 60 characters (by language:
/// English among them); a default the meter can bind, or none. At most 8, and
/// only with the "hotkeys" permission.
pub fn check(specs: &[HotkeySpec], permissions: &[String]) -> Result<(), String> {
    if specs.is_empty() {
        return Ok(());
    }
    if !permissions.iter().any(|p| p == PERMISSION) {
        return Err(format!("hotkeys need the permission \"{PERMISSION}\""));
    }
    if specs.len() > MAX_HOTKEYS {
        return Err(format!("at most {MAX_HOTKEYS} hotkeys"));
    }
    for (n, spec) in specs.iter().enumerate() {
        if !super::valid_id(&spec.id) {
            return Err(format!("hotkey id {:?}: lowercase letters, digits and '-' only", spec.id));
        }
        if specs[..n].iter().any(|s| s.id == spec.id) {
            return Err(format!("hotkey {:?} is declared twice", spec.id));
        }
        let texts: Vec<&String> = match &spec.label {
            Label::Plain(s) => vec![s],
            Label::ByLanguage(by) => {
                if !by.contains_key("en") {
                    return Err(format!("hotkey {:?}: its label needs English (en)", spec.id));
                }
                by.values().collect()
            }
        };
        if texts.iter().any(|t| t.trim().is_empty() || t.chars().count() > MAX_LABEL) {
            return Err(format!("hotkey {:?}: a label of 1 to {MAX_LABEL} characters", spec.id));
        }
        if !spec.default.trim().is_empty() && crate::platform::hotkeys::parse_hotkey_label(&spec.default).is_none() {
            return Err(format!("hotkey {:?}: default {:?} is not a key the meter can bind", spec.id, spec.default));
        }
    }
    Ok(())
}

/// The player's keys, plugin → hotkey → key label.
pub type Stored = BTreeMap<String, BTreeMap<String, String>>;

/// The keys as saved; nothing (or anything unreadable) is none set.
pub fn read_stored(text: Option<&str>) -> Stored {
    text.and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default()
}

/// A hotkey's key: the player's (even "", cleared), else its default.
pub fn key_of(stored: &Stored, plugin: &str, spec: &HotkeySpec) -> String {
    stored
        .get(plugin)
        .and_then(|keys| keys.get(&spec.id))
        .cloned()
        .unwrap_or_else(|| spec.default.trim().to_string())
}

/// Set a hotkey's key: `Some(label)` a key, `Some("")` none, `None` back to
/// its default. A label the meter can't bind is refused.
pub fn store(stored: &mut Stored, plugin: &str, id: &str, key: Option<&str>) -> Result<(), String> {
    match key.map(str::trim) {
        None => {
            if let Some(keys) = stored.get_mut(plugin) {
                keys.remove(id);
                if keys.is_empty() {
                    stored.remove(plugin);
                }
            }
        }
        Some(label) => {
            if !label.is_empty() && crate::platform::hotkeys::parse_hotkey_label(label).is_none() {
                return Err(format!("{label:?} is not a key the meter can bind"));
            }
            stored.entry(plugin.to_string()).or_default().insert(id.to_string(), label.to_string());
        }
    }
    Ok(())
}

/// Which of the plugins' keys (in order) may be registered: none that one of
/// the meter's own keys uses, or an earlier plugin key. A key of 0 (none) is
/// always admitted; it registers nothing.
pub fn admitted(meter: &[(u32, u32)], plugins: &[(u32, u32)]) -> Vec<bool> {
    let mut used: Vec<(u32, u32)> = meter.iter().filter(|(_, vk)| *vk != 0).copied().collect();
    plugins
        .iter()
        .map(|key| {
            if key.1 == 0 {
                return true;
            }
            if used.contains(key) {
                return false;
            }
            used.push(*key);
            true
        })
        .collect()
}

/// One plugin hotkey to register.
pub struct PluginKey {
    pub plugin: String,
    pub id: String,
    /// What a desktop that lists shortcuts shows (`Cooldowns: Next preset`).
    pub description: String,
    pub mods: u32,
    pub vk: u32,
}

/// The hotkeys of the plugins that are on and hold the permission, with the
/// player's keys, in plugin id order and then each manifest's.
pub fn active(app: &tauri::AppHandle) -> Vec<PluginKey> {
    let (Ok(host), Some(state)) = (super::host(app), app.try_state::<AppState>()) else { return Vec::new() };
    let stored = read_stored(state.settings.get(BINDINGS_KEY).as_deref());
    let off = host.off.read().unwrap_or_else(|p| p.into_inner()).clone();
    let loaded = host.loaded.read().unwrap_or_else(|p| p.into_inner());
    let mut plugins: Vec<&super::Loaded> = loaded
        .iter()
        .filter(|l| !off.contains(&l.manifest.id) && l.manifest.permissions.iter().any(|p| p == PERMISSION))
        .collect();
    plugins.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    let mut out = Vec::new();
    for l in plugins {
        for spec in &l.manifest.hotkeys {
            let (mods, vk) = crate::platform::hotkeys::parse_hotkey_label(&key_of(&stored, &l.manifest.id, spec)).unwrap_or((0, 0));
            out.push(PluginKey {
                plugin: l.manifest.id.clone(),
                id: spec.id.clone(),
                // On one line, no tabs: the Linux helper reads it from a
                // tab-separated argument.
                description: format!("{}: {}", l.manifest.name, spec.label.text("en"))
                    .chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect(),
                mods,
                vk,
            });
        }
    }
    out
}

/// A plugin's hotkey was pressed: tell it, if it is still on and declares it.
/// Unnumbered, as `tell_permitted` sends: a press is for now, not to replay
/// to a window opened later. A hidden page hears it as it hears other events.
pub fn fire(app: &tauri::AppHandle, plugin: &str, id: &str) {
    let Ok(host) = super::host(app) else { return };
    let declares = !host
        .on_ids(|l| {
            l.manifest.id == plugin
                && l.manifest.permissions.iter().any(|p| p == PERMISSION)
                && l.manifest.hotkeys.iter().any(|h| h.id == id)
        })
        .is_empty();
    if !declares {
        return;
    }
    tracing::info!("Hotkey: {plugin}'s {id}");
    let msg = serde_json::json!({ "plugin": plugin, "event": "hotkey", "data": { "id": id } });
    super::emit_plugin(app, plugin, msg);
}

/// A row of Settings → Keybinds → Plugins.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HotkeyRow {
    pub plugin: String,
    pub plugin_name: String,
    pub id: String,
    /// In the meter's language when the plugin gives it.
    pub label: String,
    /// The key now ("" none).
    pub key: String,
    pub default: String,
}

fn rows(app: &tauri::AppHandle) -> Result<Vec<HotkeyRow>, String> {
    let host = super::host(app)?;
    let state = app.try_state::<AppState>().ok_or("no app state")?;
    let lang = state.settings.get("dpsMeter.language").unwrap_or_else(|| "en".into());
    let stored = read_stored(state.settings.get(BINDINGS_KEY).as_deref());
    let off = host.off.read().unwrap_or_else(|p| p.into_inner()).clone();
    let loaded = host.loaded.read().unwrap_or_else(|p| p.into_inner());
    let mut plugins: Vec<&super::Loaded> = loaded
        .iter()
        .filter(|l| !off.contains(&l.manifest.id) && l.manifest.permissions.iter().any(|p| p == PERMISSION))
        .collect();
    plugins.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    Ok(plugins
        .into_iter()
        .flat_map(|l| {
            l.manifest.hotkeys.iter().map(|spec| HotkeyRow {
                plugin: l.manifest.id.clone(),
                plugin_name: l.manifest.name.clone(),
                id: spec.id.clone(),
                label: spec.label.text(&lang).to_string(),
                key: key_of(&stored, &l.manifest.id, spec),
                default: spec.default.trim().to_string(),
            })
        })
        .collect())
}

/// The plugins' hotkeys, for Settings → Keybinds.
#[tauri::command]
pub fn plugin_hotkeys(app: tauri::AppHandle) -> Result<Vec<HotkeyRow>, String> {
    rows(&app)
}

/// Set a plugin hotkey's key (`key` a label, "" none, absent its default),
/// and register the keys again.
#[tauri::command]
pub fn plugin_hotkey_set(app: tauri::AppHandle, plugin: String, id: String, key: Option<String>) -> Result<Vec<HotkeyRow>, String> {
    let host = super::host(&app)?;
    let declared = host
        .with(&plugin, |l| l.manifest.hotkeys.iter().any(|h| h.id == id))
        .unwrap_or(false);
    if !declared {
        return Err("no such plugin hotkey".into());
    }
    let state = app.try_state::<AppState>().ok_or("no app state")?;
    let mut stored = read_stored(state.settings.get(BINDINGS_KEY).as_deref());
    store(&mut stored, &plugin, &id, key.as_deref())?;
    state.settings.set(BINDINGS_KEY, &serde_json::to_string(&stored).unwrap_or_default());
    crate::app::sync_plugin_hotkeys(&app);
    rows(&app)
}

/// Every plugin hotkey back to its default (Settings' Restore defaults).
#[tauri::command]
pub fn plugin_hotkeys_reset(app: tauri::AppHandle) -> Result<Vec<HotkeyRow>, String> {
    let state = app.try_state::<AppState>().ok_or("no app state")?;
    state.settings.set(BINDINGS_KEY, "{}");
    crate::app::sync_plugin_hotkeys(&app);
    rows(&app)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(json: &str) -> Vec<HotkeySpec> {
        serde_json::from_str(json).unwrap()
    }
    fn perms(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_manifest_declares_hotkeys_plain_or_by_language() {
        let specs = spec(
            r#"[{ "id": "next-preset", "label": "Next preset", "default": "" },
                { "id": "reset", "label": { "en": "Reset", "ko": "초기화" }, "default": "Ctrl+Alt+N" },
                { "id": "bare", "label": "No default" }]"#,
        );
        assert_eq!(specs[0].label.text("ko"), "Next preset");
        assert_eq!(specs[1].label.text("ko"), "초기화");
        assert_eq!(specs[1].label.text("de"), "Reset");
        assert_eq!(specs[2].default, "");
        assert_eq!(check(&specs, &perms(&["storage", "hotkeys"])), Ok(()));
    }

    #[test]
    fn a_manifest_without_hotkeys_reads_as_before() {
        let m: crate::plugins::Manifest =
            serde_json::from_str(r#"{ "id": "x", "name": "X", "version": "1.0.0", "apiVersion": 2 }"#).unwrap();
        assert!(m.hotkeys.is_empty());
        assert_eq!(check(&m.hotkeys, &m.permissions), Ok(()));
    }

    #[test]
    fn bad_declarations_are_refused() {
        let one = |json: &str| check(&spec(json), &perms(&["hotkeys"]));
        assert!(check(&spec(r#"[{ "id": "a", "label": "A" }]"#), &perms(&["storage"])).unwrap_err().contains("permission"));
        assert!(one(r#"[{ "id": "Next", "label": "A" }]"#).is_err());
        assert!(one(r#"[{ "id": "a", "label": "A" }, { "id": "a", "label": "B" }]"#).unwrap_err().contains("twice"));
        assert!(one(r#"[{ "id": "a", "label": " " }]"#).is_err());
        assert!(one(r#"[{ "id": "a", "label": { "ko": "가" } }]"#).unwrap_err().contains("English"));
        assert!(one(r#"[{ "id": "a", "label": "A", "default": "Ctrl+Alt" }]"#).unwrap_err().contains("default"));
        let many: Vec<String> = (0..9).map(|n| format!(r#"{{ "id": "k{n}", "label": "K" }}"#)).collect();
        assert!(one(&format!("[{}]", many.join(","))).unwrap_err().contains("at most"));
        // A label that isn't text or a map of texts fails the manifest itself.
        assert!(serde_json::from_str::<Vec<HotkeySpec>>(r#"[{ "id": "a", "label": 3 }]"#).is_err());
    }

    #[test]
    fn keys_are_kept_per_plugin_and_id() {
        let specs = spec(r#"[{ "id": "next", "label": "Next", "default": "Ctrl+Alt+N" }, { "id": "other", "label": "Other" }]"#);
        let mut stored = read_stored(None);
        assert_eq!(key_of(&stored, "cooldowns", &specs[0]), "Ctrl+Alt+N");
        assert_eq!(key_of(&stored, "cooldowns", &specs[1]), "");

        store(&mut stored, "cooldowns", "other", Some("F9")).unwrap();
        store(&mut stored, "roster", "other", Some("F10")).unwrap();
        assert_eq!(key_of(&stored, "cooldowns", &specs[1]), "F9");
        assert_eq!(key_of(&stored, "roster", &specs[1]), "F10");

        // Cleared stays cleared, even with a default.
        store(&mut stored, "cooldowns", "next", Some("")).unwrap();
        assert_eq!(key_of(&stored, "cooldowns", &specs[0]), "");
        // Back to the default.
        store(&mut stored, "cooldowns", "next", None).unwrap();
        assert_eq!(key_of(&stored, "cooldowns", &specs[0]), "Ctrl+Alt+N");

        assert!(store(&mut stored, "cooldowns", "next", Some("Ctrl+Alt")).is_err());

        // Saved and read back.
        let text = serde_json::to_string(&stored).unwrap();
        let again = read_stored(Some(&text));
        assert_eq!(again, stored);
        assert_eq!(read_stored(Some("not json")), Stored::new());

        store(&mut stored, "roster", "other", None).unwrap();
        assert!(!stored.contains_key("roster"));
    }

    #[test]
    fn the_meters_own_keys_win_then_the_first_plugin() {
        let ctrl_alt_r = (0x0003, 0x52);
        let f9 = (0, 0x78);
        let f10 = (0, 0x79);
        let none = (0, 0);
        let meter = [ctrl_alt_r, (0x0003, 0x26), none];
        assert_eq!(admitted(&meter, &[ctrl_alt_r, f9, f9, none, none, f10]), vec![false, true, false, true, true, true]);
        // A meter key that is off (0) takes nothing.
        assert_eq!(admitted(&[none], &[(0x0002, 0)]), vec![true]);
        // Modifiers count: Shift+F9 is not F9.
        assert_eq!(admitted(&[f9], &[(0x0004, 0x78)]), vec![true]);
    }
}
