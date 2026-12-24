//! A bounded, read-only view of a saved widget, authorized by its trusted
//! plugin frame host. Its native label never participates in live widget state.

use super::{AppState, build_widget, is_locked, label, next_seq, on_screen, require, saved_place, screens, size_key, valid_name, window_plugin, MAX_MESSAGE};
use crate::plugins;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use tauri::Manager;
use std::sync::{MutexGuard, OnceLock, atomic::Ordering};
use std::time::Instant;
use tauri::{PhysicalPosition, PhysicalSize};

const PREFIX: &str = "widget-preview-";
const DURATION: Duration = Duration::from_secs(5);

struct Session {
    owner: String,
    generation: u64,
    active: Option<Preview>,
}

struct Preview {
    label: String,
    plugin: String,
    name: String,
    data: Value,
    expires: Instant,
    started_at: i64,
}

impl Preview {
    fn is_active(&self, label: &str, now: Instant) -> bool {
        self.label == label && now < self.expires
    }
}

impl Session {
    fn accepts(&self, owner: &str, generation: u64) -> bool {
        self.owner == owner && self.generation == generation
    }

    fn take(&mut self, matches: impl FnOnce(&Preview) -> bool) -> Option<Preview> {
        self.active.as_ref().is_some_and(matches).then(|| self.active.take()).flatten()
    }
}

fn sessions() -> MutexGuard<'static, HashMap<String, Session>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    SESSIONS.get_or_init(Mutex::default).lock().unwrap_or_else(|p| p.into_inner())
}

pub(crate) fn is_preview(label: &str) -> bool {
    label.starts_with(PREFIX)
}

pub(crate) fn register(id: &str, owner: &str) -> Option<u64> {
    if !crate::platform::window::WIDGET_PREVIEW_SUPPORTED {
        return None;
    }
    let generation = next_seq();
    // A fresh plugin_hello calls close_all before registering its frame.
    let mut sessions = sessions();
    if sessions.contains_key(id) {
        return None;
    }
    sessions.insert(id.into(), Session { owner: owner.into(), generation, active: None });
    Some(generation)
}

fn destroy(app: &tauri::AppHandle, preview: Option<Preview>) {
    if let Some(preview) = preview {
        if let Some(window) = app.get_webview_window(&preview.label) {
            crate::platform::window::hide_without_focus(&window);
            let _ = window.destroy();
        }
        plugins::emit_plugin(app, &preview.plugin, serde_json::json!({
            "plugin": preview.plugin, "event": "widget-preview-ended", "data": { "id": preview.label },
        }));
    }
}

pub(crate) fn forget(app: &tauri::AppHandle, id: &str) {
    let removed = sessions().remove(id);
    destroy(app, removed.and_then(|s| s.active));
}

pub(crate) fn forget_owner(app: &tauri::AppHandle, owner: &str) {
    if !plugins::is_plugin_window(owner) {
        return;
    }
    let removed: Vec<_> = {
        let mut sessions = sessions();
        let ids: Vec<_> = sessions.iter().filter(|(_, s)| s.owner == owner).map(|(id, _)| id.clone()).collect();
        ids.into_iter().filter_map(|id| sessions.remove(&id)).collect()
    };
    for session in removed {
        destroy(app, session.active);
    }
}

pub(crate) fn cancel_all(app: &tauri::AppHandle) {
    let active: Vec<_> = sessions().values_mut().filter_map(|s| s.active.take()).collect();
    for preview in active {
        destroy(app, Some(preview));
    }
}

fn cancel(app: &tauri::AppHandle, id: &str, matches: impl FnOnce(&Preview) -> bool) {
    let removed = sessions().get_mut(id).and_then(|s| s.take(matches));
    destroy(app, removed);
}

pub(crate) fn cancel_for_plugin(app: &tauri::AppHandle, id: &str) {
    cancel(app, id, |_| true);
}

pub(crate) fn cancel_if_live(app: &tauri::AppHandle, id: &str, name: &str) {
    let previewing = sessions().get(id).and_then(|s| s.active.as_ref()).is_some_and(|p| p.name == name);
    if previewing && live_shown(app, id, name) {
        cancel(app, id, |p| p.name == name);
    }
}

fn live_shown(app: &tauri::AppHandle, id: &str, name: &str) -> bool {
    app.get_webview_window(&label(id, name)).is_some_and(|w| plugins::shown_on_screen(&w))
}

fn allowed_now(app: &tauri::AppHandle, id: &str, name: &str, owner: &str) -> bool {
    let widget = label(id, name);
    let global_focus_hide = app.try_state::<AppState>()
        .is_some_and(|s| s.settings.get("dpsMeter.autoHideMeter").as_deref() == Some("true"));
    !plugins::PINS_HIDDEN.load(Ordering::Relaxed)
        && !crate::layout::editing()
        && !(global_focus_hide && !crate::platform::window::front_is_ours_or_game())
        && !crate::app::plugin_surface_needs_focus_hold(app, &widget)
        && (!crate::game_menus::hiding(app) || plugins::shows_in_menus(app, &widget))
        && (owner != plugins::dock::LABEL || plugins::dock::shown_members(app).iter().any(|member| member == id))
        && !plugins::disabled(app).iter().any(|off| off == id)
        && require(app, id, "widgets").is_ok()
}

fn active(id: &str, label: &str) -> bool {
    let now = Instant::now();
    sessions().get(id).and_then(|s| s.active.as_ref()).is_some_and(|p| p.is_active(label, now))
}

fn saved_size(value: &str) -> Option<(f64, f64)> {
    let mut parts = value.split(',').map(str::trim);
    let (width, height) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    [width, height].iter().all(|v| (24.0..=800.0).contains(v)).then_some((width, height))
}

fn saved_widget_size(settings: &crate::config::settings::Settings, id: &str, name: &str) -> Option<(f64, f64)> {
    saved_size(&settings.get(&size_key(id, name))?)
}

fn geometry(app: &tauri::AppHandle, id: &str, name: &str) -> Option<(PhysicalPosition<i32>, PhysicalSize<u32>)> {
    let state = app.try_state::<AppState>()?;
    let at = saved_place(app, id, name)?;
    let (width, height) = saved_widget_size(&state.settings, id, name)?;
    let monitor = app.monitor_from_point(f64::from(at.0), f64::from(at.1)).ok()??;
    let size = tauri::LogicalSize::new(crate::ui_scale::css(width), crate::ui_scale::css(height))
        .to_physical::<u32>(monitor.scale_factor());
    // Reuse the normal bounds check without its corrective settings write.
    let rect = (at.0, at.1, size.width as i32, size.height as i32);
    (on_screen(rect, &screens(app)) == at).then_some((PhysicalPosition::new(at.0, at.1), size))
}

pub(super) fn hello(app: &tauri::AppHandle, label: &str) -> Result<Value, String> {
    let sessions = sessions();
    let (id, preview) = sessions.iter().find_map(|(id, session)| {
        session.active.as_ref().filter(|p| p.is_active(label, Instant::now())).map(|p| (id, p))
    }).ok_or("preview ended")?;
    let language = app.try_state::<AppState>().and_then(|s| s.settings.get("dpsMeter.language"));
    Ok(serde_json::json!({
        "locked": is_locked(app, id),
        "language": language,
        "data": preview.data,
        "previewStartedAt": preview.started_at,
    }))
}

/// Only the trusted plugin frame host invokes this, after its own named
/// confirmation. The sandbox has no IPC, and commands are scoped by label.
#[tauri::command]
pub(crate) async fn plugin_widget_preview(
    app: tauri::AppHandle, window: tauri::WebviewWindow, plugin: Option<String>,
    name: String, data: Value, session: u64,
) -> Result<Value, String> {
    let status = |status| Ok(serde_json::json!({ "status": status }));
    let id = window_plugin(&window, plugin.as_deref())?;
    require(&app, &id, "widgets")?;
    if !valid_name(&name) || serde_json::to_vec(&data).map_or(true, |bytes| bytes.len() > MAX_MESSAGE) {
        return Err("invalid widget preview name or data".into());
    }
    let owner = window.label().to_owned();
    if !crate::platform::window::WIDGET_PREVIEW_SUPPORTED || !plugins::shown_on_screen(&window) || !allowed_now(&app, &id, &name, &owner) {
        return status("unavailable");
    }
    if live_shown(&app, &id, &name) {
        return status("already-visible");
    }
    let Some((at, size)) = geometry(&app, &id, &name) else {
        return status("unavailable");
    };
    let label = format!("{PREFIX}{}", next_seq());
    let expires = Instant::now() + DURATION;
    let started_at = crate::clock::now_ms();
    let expires_at = started_at + DURATION.as_millis() as i64;
    let previous = {
        let mut sessions = sessions();
        let Some(slot) = sessions.get_mut(&id).filter(|s| s.accepts(&owner, session)) else {
            return status("cancelled");
        };
        slot.active.replace(Preview { label: label.clone(), plugin: id.clone(), name: name.clone(), data, expires, started_at })
    };
    destroy(&app, previous);

    let (watch_app, watch_id, watch_name, watch_owner, watch_label) =
        (app.clone(), id.clone(), name.clone(), owner.clone(), label.clone());
    tauri::async_runtime::spawn(async move {
        while active(&watch_id, &watch_label)
            && allowed_now(&watch_app, &watch_id, &watch_name, &watch_owner)
            && !live_shown(&watch_app, &watch_id, &watch_name)
        {
            tokio::time::sleep_until(expires.min(Instant::now() + Duration::from_millis(50)).into()).await;
        }
        cancel(&watch_app, &watch_id, |p| p.label == watch_label);
    });

    let script = format!(
        "window.__A2_PLUGIN_ID__ = {}; window.__A2_WIDGET__ = {}; window.__A2_WIDGET_PREVIEW__ = true;",
        serde_json::to_string(&id).unwrap_or_default(), serde_json::to_string(&name).unwrap_or_default(),
    );
    let front = crate::platform::window::front_window();
    let widget = match build_widget(&app, label.clone(), "Widget preview".into(), script, 64.0, 64.0, false) {
        Ok(widget) => widget,
        Err(error) => {
            cancel(&app, &id, |p| p.label == label);
            tracing::debug!("Widget preview could not start: {error}");
            return status("unavailable");
        }
    };
    let (send, receive) = tokio::sync::oneshot::channel();
    let (ui_app, ui_id, ui_label) = (app.clone(), id.clone(), label.clone());
    let reveal = widget.clone();
    let queued = app.run_on_main_thread(move || {
        let show = || {
            if !active(&ui_id, &ui_label) || !allowed_now(&ui_app, &ui_id, &name, &owner)
                || live_shown(&ui_app, &ui_id, &name)
            {
                return "cancelled";
            }
            crate::platform::window::never_activate(&reveal, front);
            crate::platform::window::set_size_and_position(&reveal, size.into(), at);
            if reveal.outer_position().ok() != Some(at) || reveal.outer_size().ok() != Some(size)
                || reveal.set_ignore_cursor_events(true).is_err()
            {
                return "unavailable";
            }
            if !active(&ui_id, &ui_label) {
                return "cancelled";
            }
            crate::platform::window::show_on_top_without_focus(&reveal);
            if reveal.is_visible().unwrap_or(false) { "started" } else { "unavailable" }
        };
        let _ = send.send(show());
    });
    let outcome = if queued.is_ok() { receive.await.unwrap_or("unavailable") } else { "unavailable" };
    if outcome != "started" {
        cancel(&app, &id, |p| p.label == label);
        let _ = widget.destroy(); // The lease may have expired during native creation.
    }
    if outcome == "started" {
        Ok(serde_json::json!({ "status": outcome, "id": label, "expiresAt": expires_at }))
    } else {
        status(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(label: &str, start: Instant) -> Preview {
        Preview { label: label.into(), plugin: "example".into(), name: "pin".into(), data: Value::Null, expires: start + DURATION, started_at: 0 }
    }

    #[test]
    fn preview_widget_permission_boundary() {
        for label in ["plugin-example", plugins::dock::LABEL] {
            assert!(plugins::allowed_from(label, "plugin_widget_preview"));
        }
        for label in ["main", "settings", "pw_example_pin", "widget-preview-1"] {
            assert!(!plugins::allowed_from(label, "plugin_widget_preview"));
        }
        let label = "widget-preview-1";
        assert!(plugins::allowed_from(label, "plugin_widget_hello"));
        assert!(!plugins::allowed_from(label, "plugin_widget_drag"));
        assert!(!plugins::allowed_from(label, "update_settings"));
        assert_eq!(super::super::parse_label(label), None);
    }

    #[test]
    fn preview_lease_expires_and_old_timers_cannot_cancel_replacements() {
        let start = Instant::now();
        let first = preview("widget-preview-1", start);
        assert!(first.is_active(&first.label, start + Duration::from_millis(4999)));
        assert!(!first.is_active(&first.label, start + Duration::from_secs(5)));

        let mut session = Session { owner: "plugin-example".into(), generation: 10, active: Some(first) };
        assert!(session.accepts("plugin-example", 10));
        assert!(!session.accepts("plugin-example", 9));
        assert!(!session.accepts(plugins::dock::LABEL, 10));

        let second = preview("widget-preview-2", start + Duration::from_secs(1));
        assert_eq!(session.active.replace(second).unwrap().label, "widget-preview-1");
        assert!(session.take(|p| p.label == "widget-preview-1").is_none());
        assert_eq!(session.take(|_| true).unwrap().label, "widget-preview-2");
        assert!(session.active.is_none());
    }

    #[test]
    fn preview_reads_existing_geometry_without_refreshing_its_timestamp() {
        let dir = std::env::temp_dir().join(format!("a2t-widget-preview-{}-{}", std::process::id(), next_seq()));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("settings.json");
        let settings = serde_json::json!({
            (size_key("example", "pin")): "110,40,17",
            (super::super::place_key("example", "pin")): "800,500",
            (super::super::locked_key("example")): "true",
        }).to_string();
        std::fs::write(&file, &settings).unwrap();
        let store = crate::config::settings::Settings::new(dir.clone());
        let before = store.get_all();
        assert_eq!(saved_widget_size(&store, "example", "pin"), Some((110.0, 40.0)));
        assert_eq!(saved_widget_size(&store, "example", "unknown"), None);
        assert_eq!(saved_size("NaN,40,17"), None);
        assert_eq!(saved_size("110,2000,17"), None);
        assert_eq!(store.get_all(), before);
        store.flush().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), settings);
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
