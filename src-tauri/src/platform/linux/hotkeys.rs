//! Global hotkeys on Linux, through the desktop's GlobalShortcuts portal
//! (`org.freedesktop.portal.GlobalShortcuts`).
//!
//! Wayland lets no app grab keys for itself: the desktop owns them, and an app
//! asks the portal for named shortcuts. KDE Plasma 6 (Bazzite's desktop) shows
//! the meter's shortcuts with the keys it suggests and lets the user keep or
//! change them; GNOME 48 and later do the same. Hyprland's portal ignores the
//! suggested keys: the user binds each shortcut in their config with the
//! `global` dispatcher, by the id `hyprctl globalshortcuts` lists
//! (`com.a2tools.dps-meter:reset`), as docs/linux.md shows. With no portal, or
//! one without GlobalShortcuts, there are no hotkeys, as before.
//!
//! In an X11 session (Linux Mint's Cinnamon, which has no GlobalShortcuts
//! portal: "No such interface", a player on Mint 22.3) the helper grabs the
//! keys itself from the X server (`grab_x11`), as set in the meter's Settings.
//! Also where the portal is missing but an X display is there (XWayland): the
//! keys then reach it while an X11 window, as the game under Proton, is in
//! front.
//!
//! The keys are only suggestions here, so the meter's own Keybinds settings
//! decide what is suggested; the desktop decides what is bound.
//!
//! The portal work runs in a helper process, `a2tools-hotkeys`, never in the
//! meter. The portal reads a caller's /proc/<pid>/root, and Linux refuses that
//! to a program lacking the capabilities its target holds: the packaged meter
//! holds cap_net_raw (for capture) and the portal does not, so every call the
//! meter made was refused ("Unable to open /proc/<pid>/root", #42), dumpable
//! or not. The helper is a separate executable without file capabilities, and
//! a program the meter starts does not inherit the meter's, so the portal
//! reads it like any app. It reports back on stdout: `status <id> ok|taken`
//! and `fire <id>`.

use std::collections::HashMap;
use std::sync::Mutex;

use tracing::{info, warn};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
/// The app id the shortcuts are filed under: Tauri's identifier. The .deb and
/// .rpm name their desktop file after the product ("A2Tools DPS Meter"),
/// which is no valid app id, so the identifier is registered instead.
const APP_ID: &str = "com.a2tools.dps-meter";

/// The shortcut ids, stable: Hyprland users bind them by name.
const RELOAD: &str = "reset";
const TOGGLE: &str = "toggle";
const LOCK: &str = "lock";
const PLUGINS: &str = "plugins";
const LAYOUT: &str = "layout";
const SETTINGS: &str = "settings";

/// A binding's shortcut id and the description the desktop shows. A
/// plugin's hotkey (`plugin:<plugin>:<id>`) is filed as `plugin.<plugin>.<id>`,
/// described as the plugin names it (`Cooldowns: Next preset`).
fn shortcut_of(binding: &crate::platform::hotkeys::Binding) -> Option<(String, String)> {
    let (id, description) = match binding.name.as_str() {
        "reload" => (RELOAD, "Reset the meter"),
        "toggle" => (TOGGLE, "Show or hide the meter"),
        "lock" => (LOCK, "Turn the click-through lock on or off"),
        "plugins" => (PLUGINS, "Bring back the open plugin windows"),
        "layout" => (LAYOUT, "Edit the layout of the meter and plugin widgets"),
        "settings" => (SETTINGS, "Open or close Settings"),
        name => {
            let id = plugin_shortcut_id(name)?;
            let description = binding.description.clone().unwrap_or_else(|| id.clone());
            return Some((id, description));
        }
    };
    Some((id.to_string(), description.to_string()))
}

/// `plugin:<plugin>:<id>` as a shortcut id, `plugin.<plugin>.<id>`: no colon,
/// which Hyprland's `global` dispatcher reads as the app id's end.
fn plugin_shortcut_id(name: &str) -> Option<String> {
    let rest = name.strip_prefix("plugin:")?;
    let (plugin, id) = rest.split_once(':')?;
    let id = format!("plugin.{plugin}.{id}");
    plugin_shortcut_ok(&id).then_some(id)
}

/// Whether the helper takes a plugin's shortcut id: lowercase letters,
/// digits and '-' in each part, as plugin and hotkey ids are.
fn plugin_shortcut_ok(id: &str) -> bool {
    id.len() <= 96
        && id.strip_prefix("plugin.").and_then(|r| r.split_once('.')).is_some_and(|(p, h)| {
            let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            ok(p) && ok(h)
        })
}

/// Off until the user turns them on (Settings → Keybinds): the desktop asks
/// to approve the shortcuts, which should not appear unasked.
pub const DEFAULT_ON: bool = false;

/// The helper's file name, next to the meter's own executable.
const HELPER: &str = "a2tools-hotkeys";

pub struct HotkeyManager {
    /// The running helper, if any.
    child: Mutex<Option<std::process::Child>>,
}

impl HotkeyManager {
    pub fn new() -> Self {
        Self {
            child: Mutex::new(None),
        }
    }

    /// Start the helper with the shortcuts and act on what it reports.
    /// The numbers are the Win32 modifier flags and virtual-key codes settings
    /// store (`parse_hotkey_label`); a key of 0 leaves that shortcut out.
    pub fn start(
        &self,
        bindings: Vec<crate::platform::hotkeys::Binding>,
        on_status: impl Fn(&str, &'static str, Option<String>) + Send + 'static,
    ) {
        use std::io::BufRead;
        use std::process::{Command, Stdio};

        let mut slot = self.child.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(child) = slot.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                return;
            }
        }
        let mut args = Vec::new();
        for binding in &bindings {
            let Some((id, description)) = shortcut_of(binding) else { continue };
            if binding.vk != 0 {
                args.push("--shortcut".to_string());
                args.push(format!("{id}\t{description}\t{}", trigger(binding.mods, binding.vk).unwrap_or_default()));
            }
        }
        let path = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join(HELPER)))
            .filter(|path| path.exists())
            // Where the packages put it; never looked up on PATH (audit I1).
            .unwrap_or_else(|| std::path::Path::new("/usr/bin").join(HELPER));
        let mut child = match Command::new(&path)
            .args(&args)
            // Its stdin is how it learns the meter is gone: it exits at EOF.
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                warn!("Global hotkeys unavailable: cannot start {}: {e}", path.display());
                return;
            }
        };
        let Some(stdout) = child.stdout.take() else { return };
        *slot = Some(child);
        drop(slot);

        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                let mut parts = line.splitn(3, ' ');
                match (parts.next(), parts.next(), parts.next()) {
                    (Some("fire"), Some(id), _) => {
                        let fired = bindings.iter().find(|b| shortcut_of(b).is_some_and(|(s, _)| s == id));
                        if let Some(binding) = fired {
                            (binding.on_fire)();
                        }
                    }
                    (Some("status"), Some(id), Some(rest)) => {
                        // "<state>" or "<state> <the key the desktop gave>".
                        let (state, assigned) = rest.split_once(' ').unwrap_or((rest, ""));
                        let state = match state {
                            "ok" => "ok",
                            "unset" => "unset",
                            _ => "taken",
                        };
                        let assigned = Some(assigned.trim().to_string()).filter(|a| !a.is_empty());
                        // The settings' name for it (`reset` is the reload key).
                        let named = bindings.iter().find(|b| shortcut_of(b).is_some_and(|(s, _)| s == id));
                        if let Some(key) = named.map(|b| b.name.as_str()) {
                            info!("Hotkey {key}: {state}{}", assigned.as_deref().map(|a| format!(" ({a})")).unwrap_or_default());
                            on_status(key, state, assigned);
                        }
                    }
                    (Some("error"), _, _) => warn!("Global hotkeys unavailable: {}", &line[6.min(line.len())..]),
                    _ => info!("Hotkeys helper: {line}"),
                }
            }
        });
    }

    /// Open the desktop's own shortcut settings, where the player gives the
    /// meter's shortcuts their keys: KDE keeps the key it stored the first
    /// time and takes no new suggestion after, so a key changed in the meter's
    /// Settings changes nothing there (and a dismissed first dialog leaves
    /// them all without a key, as a CachyOS player's were, 2026-10-19).
    /// KDE's and GNOME's settings by name; elsewhere the portal's own
    /// ConfigureShortcuts, through the helper.
    pub fn open_desktop_settings(&self) -> Result<(), String> {
        use std::io::Write;
        use std::process::Command;
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_uppercase();
        let tries: &[&[&str]] = if desktop.contains("KDE") {
            &[&["systemsettings", "kcm_keys"], &["kcmshell6", "kcm_keys"], &["kcmshell5", "kcm_keys"]]
        } else if desktop.contains("GNOME") {
            &[&["gnome-control-center", "keyboard"]]
        } else {
            &[]
        };
        for args in tries {
            if Command::new(args[0]).args(&args[1..]).spawn().is_ok() {
                return Ok(());
            }
        }
        let mut slot = self.child.lock().unwrap_or_else(|p| p.into_inner());
        let stdin = slot.as_mut().and_then(|c| c.stdin.as_mut()).ok_or("keybinds are off")?;
        writeln!(stdin, "configure").map_err(|e| e.to_string())
    }

    /// Stop the helper. Its portal session ends with it, so the desktop
    /// drops the shortcuts.
    pub fn stop(&self) {
        let child = self.child.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The helper's whole life: register the shortcuts given as
/// `--shortcut "<id>\t<description>\t<trigger>"`, print what happens, and
/// exit when the meter closes our stdin (or dies). Returns the exit code.
pub fn run_helper() -> i32 {
    use std::io::Write;

    let mut wanted: Vec<(&'static str, &'static str, Option<String>)> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg != "--shortcut" {
            continue;
        }
        let Some(spec) = args.next() else { break };
        let mut fields = spec.splitn(3, '\t');
        let (Some(id), Some(description)) = (fields.next(), fields.next()) else { continue };
        let trigger = fields.next().filter(|t| !t.is_empty()).map(str::to_string);
        // Known ids only (the meter's, and plugins' in their own form): they
        // are what the portal and Hyprland are told. The layout key was left
        // out here before, so it never reached the desktop.
        let id: &'static str = match [RELOAD, TOGGLE, LOCK, PLUGINS, LAYOUT, SETTINGS].into_iter().find(|known| *known == id) {
            Some(known) => known,
            None if plugin_shortcut_ok(id) => Box::leak(id.to_string().into_boxed_str()),
            None => continue,
        };
        let description: &'static str = Box::leak(description.to_string().into_boxed_str());
        wanted.push((id, description, trigger));
    }
    if wanted.is_empty() {
        println!("error no shortcuts given");
        return 2;
    }

    // The meter closing our stdin, or exiting, ends us too. A "configure"
    // line asks the portal to show its shortcut settings for our session.
    std::thread::spawn(|| {
        use std::io::BufRead;
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if line.trim() == "configure" {
                if let Err(e) = configure() {
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "error ConfigureShortcuts: {e}");
                    let _ = out.flush();
                }
            }
        }
        std::process::exit(0);
    });

    let say = |line: String| {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    };
    let slot = Mutex::new(None);
    let status = |id: &str, state: &str, assigned: Option<&str>| {
        say(match assigned {
            Some(a) => format!("status {id} {state} {a}"),
            None => format!("status {id} {state}"),
        })
    };
    let x_display = std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty());
    if x_display && std::env::var_os("WAYLAND_DISPLAY").is_none_or(|d| d.is_empty()) {
        return grab_x11(&wanted, &status, |id| say(format!("fire {id}")), &say);
    }
    match listen(&wanted, &slot, &status, |id| say(format!("fire {id}"))) {
        Ok(()) => 0,
        Err(e) if x_display => {
            say(format!("info no GlobalShortcuts portal ({e}): keys grabbed from X11 instead"));
            grab_x11(&wanted, &status, |id| say(format!("fire {id}")), &say)
        }
        Err(e) => {
            say(format!("error {e} (no GlobalShortcuts portal?)"));
            1
        }
    }
}

/// A trigger (`CTRL+ALT+r`) as X11 modifier masks and the key's name.
fn x11_keys(trigger: &str) -> Option<(u32, String)> {
    use x11_dl::xlib;
    let mut mods = 0u32;
    let mut key = None;
    for part in trigger.split('+') {
        match part {
            "CTRL" => mods |= xlib::ControlMask,
            "ALT" => mods |= xlib::Mod1Mask,
            "SHIFT" => mods |= xlib::ShiftMask,
            "LOGO" => mods |= xlib::Mod4Mask,
            k if !k.is_empty() => key = Some(k.to_string()),
            _ => {}
        }
    }
    Some((mods, key?))
}

/// Set by `x11_error` when the X server refuses a grab: another app holds
/// that key (BadAccess).
static X11_REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe extern "C" fn x11_error(_: *mut x11_dl::xlib::Display, event: *mut x11_dl::xlib::XErrorEvent) -> std::os::raw::c_int {
    // SAFETY: Xlib hands its error handler a valid event.
    if unsafe { (*event).error_code } == x11_dl::xlib::BadAccess {
        X11_REFUSED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    0
}

/// Grab each shortcut's key on the X server's root window and call `fire`
/// with its id as it is pressed (once per press, not again as it repeats),
/// until the meter closes our stdin. In the helper, never in the meter: the
/// error handler is the process's, and GTK has its own there. With Caps Lock
/// or Num Lock on too.
fn grab_x11(
    wanted: &[(&'static str, &'static str, Option<String>)],
    status: &dyn Fn(&str, &str, Option<&str>),
    fire: impl Fn(&str),
    say: &dyn Fn(String),
) -> i32 {
    use std::sync::atomic::Ordering;
    use x11_dl::xlib;
    let Ok(x) = xlib::Xlib::open() else {
        say("error cannot load libX11".into());
        return 1;
    };
    // SAFETY: plain Xlib calls on a display this thread opened and alone uses;
    // the strings passed live across each call.
    unsafe {
        let display = (x.XOpenDisplay)(std::ptr::null());
        if display.is_null() {
            say("error cannot open the X display".into());
            return 1;
        }
        (x.XSetErrorHandler)(Some(x11_error));
        let root = (x.XDefaultRootWindow)(display);
        // Held keys repeat as presses alone, not release and press again.
        let mut supported = 0;
        (x.XkbSetDetectableAutoRepeat)(display, 1, &mut supported);
        let locks = [0, xlib::LockMask, xlib::Mod2Mask, xlib::LockMask | xlib::Mod2Mask];
        let mut grabbed: Vec<(u32, u32, &'static str)> = Vec::new();
        // The keys are the meter's own here, as set in its Settings: no desktop
        // gives or keeps them, so no status points to the desktop's shortcut
        // settings (Mint's Cinnamon has none for the meter: its "Desktop
        // shortcuts" button only said "no portal session"). A key this
        // keyboard can't send is "taken": pick another.
        for (id, _, trigger) in wanted {
            let Some((mods, key)) = trigger.as_deref().and_then(x11_keys) else {
                status(id, "taken", None);
                continue;
            };
            let Ok(name) = std::ffi::CString::new(key) else { continue };
            let keysym = (x.XStringToKeysym)(name.as_ptr());
            let keycode = if keysym == 0 { 0 } else { (x.XKeysymToKeycode)(display, keysym) };
            if keycode == 0 {
                status(id, "taken", None);
                continue;
            }
            X11_REFUSED.store(false, Ordering::Relaxed);
            for lock in locks {
                (x.XGrabKey)(display, keycode.into(), mods | lock, root, 1, xlib::GrabModeAsync, xlib::GrabModeAsync);
            }
            (x.XSync)(display, 0);
            if X11_REFUSED.load(Ordering::Relaxed) {
                for lock in locks {
                    (x.XUngrabKey)(display, keycode.into(), mods | lock, root);
                }
                (x.XSync)(display, 0);
                status(id, "taken", None);
            } else {
                status(id, "ok", None);
                grabbed.push((keycode.into(), mods, *id));
            }
        }
        say(format!("info X11: {} of {} keys grabbed", grabbed.len(), wanted.len()));
        let mut down: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let held = xlib::ShiftMask | xlib::ControlMask | xlib::Mod1Mask | xlib::Mod4Mask;
        let mut event: xlib::XEvent = std::mem::zeroed();
        loop {
            (x.XNextEvent)(display, &mut event);
            match event.get_type() {
                xlib::KeyPress => {
                    let key = event.key;
                    let hit = grabbed.iter().find(|(code, mods, _)| *code == key.keycode && *mods == key.state & held);
                    if let Some((code, _, id)) = hit
                        && down.insert(*code)
                    {
                        fire(id);
                    }
                }
                xlib::KeyRelease => {
                    down.remove(&event.key.keycode);
                }
                _ => {}
            }
        }
    }
}

/// The portal's trigger for a Win32 modifier set and key (`CTRL+ALT+r`), in
/// the shortcuts spec's form: modifiers by name, the key by its XKB name.
/// `None` for a key it has no name for; the shortcut is still bound, without
/// a suggestion.
fn trigger(mods: u32, vk: u32) -> Option<String> {
    let key = match vk {
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0x41..=0x5A => ((vk as u8).to_ascii_lowercase() as char).to_string(),
        0x70..=0x7B => format!("F{}", vk - 0x6F),
        0x08 => "BackSpace".into(),
        0x09 => "Tab".into(),
        0x0D => "Return".into(),
        0x1B => "Escape".into(),
        0x20 => "space".into(),
        0x21 => "Page_Up".into(),
        0x22 => "Page_Down".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        0x7C..=0x87 => format!("F{}", vk - 0x6F),
        0x60..=0x69 => format!("KP_{}", vk - 0x60),
        0x6A => "KP_Multiply".into(),
        0x6B => "KP_Add".into(),
        0x6D => "KP_Subtract".into(),
        0x6E => "KP_Decimal".into(),
        0x6F => "KP_Divide".into(),
        0x13 => "Pause".into(),
        0x91 => "Scroll_Lock".into(),
        0xBA => "semicolon".into(),
        0xBB => "equal".into(),
        0xBC => "comma".into(),
        0xBD => "minus".into(),
        0xBE => "period".into(),
        0xBF => "slash".into(),
        0xC0 => "grave".into(),
        0xDB => "bracketleft".into(),
        0xDC => "backslash".into(),
        0xDD => "bracketright".into(),
        0xDE => "apostrophe".into(),
        _ => return None,
    };
    let mut parts: Vec<&str> = Vec::new();
    if mods & 0x0002 != 0 {
        parts.push("CTRL");
    }
    if mods & 0x0001 != 0 {
        parts.push("ALT");
    }
    if mods & 0x0004 != 0 {
        parts.push("SHIFT");
    }
    if mods & 0x0008 != 0 {
        parts.push("LOGO");
    }
    let mut out = parts.join("+");
    if !out.is_empty() {
        out.push('+');
    }
    out.push_str(&key);
    Some(out)
}

/// Which shortcuts the desktop gave a key, from BindShortcuts' `shortcuts`
/// result (`a(sa{sv})`, each with its `trigger_description`). A shortcut the
/// desktop bound to nothing, because its suggested keys were taken, comes
/// back with an empty description. `None` when the desktop says nothing.
fn assigned(results: &HashMap<String, OwnedValue>) -> Option<Vec<(String, Option<String>)>> {
    let list = results.get("shortcuts")?;
    let array = list.downcast_ref::<zbus::zvariant::Array>().ok()?;
    let mut out = Vec::new();
    for item in array.iter() {
        let Value::Structure(entry) = item else { continue };
        let fields = entry.fields();
        let Some(Value::Str(id)) = fields.first() else { continue };
        let Some(Value::Dict(props)) = fields.get(1) else { continue };
        let described = props
            .get::<&str, Value>(&"trigger_description")
            .ok()
            .flatten()
            .and_then(|v| text_of(&v));
        out.push((id.as_str().to_string(), described));
    }
    Some(out)
}

/// The text in it, through any `v` wrapping, if any.
fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::Str(s) => Some(s.as_str().trim().to_string()).filter(|t| !t.is_empty()),
        Value::Value(inner) => text_of(inner),
        _ => None,
    }
}

/// Register, open a session, bind the shortcuts and call `fire` with each
/// activated shortcut's id until the connection closes. `status(id, state,
/// key)` reports, per shortcut, the key the desktop gave it, or `unset`.
fn listen(
    wanted: &[(&'static str, &'static str, Option<String>)],
    slot: &Mutex<Option<Connection>>,
    status: &dyn Fn(&str, &str, Option<&str>),
    fire: impl Fn(&str),
) -> zbus::Result<()> {
    let connection = Connection::session()?;

    // A host (unsandboxed) app says who it is before any other portal call,
    // so the desktop files its shortcuts under the meter rather than an
    // unnamed app. Portals before 1.19 have no registry: carry on without.
    let registry = proxy(&connection, PORTAL_PATH, "org.freedesktop.host.portal.Registry")?;
    let no_options: HashMap<&str, Value> = HashMap::new();
    if let Err(e) = registry.call::<_, _, ()>("Register", &(APP_ID, no_options)) {
        info!("Portal registry unavailable ({e}); binding shortcuts unregistered");
    }

    let portal = proxy(&connection, PORTAL_PATH, SHORTCUTS)?;
    // Listen before binding, so no activation is missed.
    let activations = portal.receive_signal("Activated")?;

    let mut options: HashMap<&str, Value> = HashMap::new();
    options.insert("handle_token", Value::from("a2t_session_req"));
    options.insert("session_handle_token", Value::from("a2t_session"));
    let (code, results) =
        request(&connection, &portal, "a2t_session_req", "CreateSession", &(options,), || {})?;
    if code != 0 {
        return Err(zbus::Error::Failure(format!("CreateSession refused ({code})")));
    }
    let session: String = results
        .get("session_handle")
        .and_then(|v| v.downcast_ref::<&str>().ok().map(str::to_string))
        .ok_or_else(|| zbus::Error::Failure("CreateSession gave no session".into()))?;
    let session_path = ObjectPath::try_from(session.as_str())?;

    let shortcuts: Vec<(&str, HashMap<&str, Value>)> = wanted
        .iter()
        .map(|(id, description, trigger)| {
            let mut props: HashMap<&str, Value> = HashMap::new();
            props.insert("description", Value::from(*description));
            if let Some(t) = trigger {
                props.insert("preferred_trigger", Value::from(t.as_str()));
            }
            (*id, props)
        })
        .collect();
    let mut bind_options: HashMap<&str, Value> = HashMap::new();
    bind_options.insert("handle_token", Value::from("a2t_bind_req"));
    let (code, bound) = request(
        &connection,
        &portal,
        "a2t_bind_req",
        "BindShortcuts",
        &(&session_path, shortcuts, "", bind_options),
        || {},
    )?;
    if code != 0 {
        // 1: the user dismissed the desktop's dialog. Nothing is bound.
        return Err(zbus::Error::Failure(format!("BindShortcuts refused ({code})")));
    }
    info!(
        "Global hotkeys bound through the portal: {}",
        wanted
            .iter()
            .map(|(id, _, t)| format!("{APP_ID}:{id}={}", t.as_deref().unwrap_or("-")))
            .collect::<Vec<_>>()
            .join(", ")
    );

    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        // Hyprland's portal assigns no keys; the meter binds them itself and
        // knows which it could.
        hyprland_bind(wanted, status);
    } else if let Some(assigned) = assigned(&bound) {
        // On KDE, keys changed in the meter's Settings are set there too.
        let followed = if is_kde() { kde_follow_meter_keys(&connection, wanted, status) } else { Default::default() };
        // The key the desktop gave each, or none: on KDE the first one stays,
        // and a dismissed first dialog left them all without one. Not
        // "taken": the desktop says no more than that it has no key.
        for (id, key) in assigned {
            if followed.contains(id.as_str()) {
                continue;
            }
            match key {
                Some(key) => status(&id, "ok", Some(&key)),
                None => status(&id, "unset", None),
            }
        }
    }

    *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(connection.clone());
    *session_slot().lock().unwrap_or_else(|p| p.into_inner()) = Some((connection.clone(), session.clone()));
    for message in activations {
        let body = message.body();
        let Ok((from, id, _time, _options)) =
            body.deserialize::<(ObjectPath<'_>, &str, u64, HashMap<&str, OwnedValue>)>()
        else {
            continue;
        };
        if from.as_str() == session_path.as_str() {
            fire(id);
        }
    }
    Ok(())
}

fn is_kde() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.to_uppercase().contains("KDE"))
}

/// The meter's component in KDE's global shortcuts (kglobalaccel), as the
/// portal files it: the app id, and the name KDE's Shortcuts settings show.
const KDE_COMPONENT: &str = APP_ID;
const KDE_COMPONENT_NAME: &str = "A2Tools DPS Meter";

/// Where the keys last suggested to KDE are kept, by shortcut id, to tell a
/// key changed in the meter's Settings from one the player set in KDE's.
fn kde_suggested_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share")))?;
    Some(base.join(APP_ID).join("kde-shortcuts.json"))
}

/// KDE keeps the key a shortcut was first given and takes no later
/// suggestion, so a key changed in the meter's Settings did nothing there:
/// Settings said "Your desktop uses …" until the player removed the old one
/// in KDE's Shortcuts (Catson, 2026-12-06). A key changed in the meter since
/// the last start is set in KDE directly (setForeignShortcutKeys, as KDE's
/// own settings do), when no other shortcut has it; "taken" when one does.
/// A key the player set in KDE's own settings is left as it is: the meter's
/// key did not change. The first start only notes the keys. Returns the ids
/// it reported a status for.
fn kde_follow_meter_keys(
    connection: &Connection,
    wanted: &[(&'static str, &'static str, Option<String>)],
    status: &dyn Fn(&str, &str, Option<&str>),
) -> std::collections::HashSet<&'static str> {
    let mut followed = std::collections::HashSet::new();
    let Some(path) = kde_suggested_path() else { return followed };
    let mut last: HashMap<String, String> = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let first = last.is_empty();
    let Ok(accel) = kde_accel(connection) else { return followed };
    for (id, description, trigger) in wanted {
        let Some(trigger) = trigger else { continue };
        let changed = !first && last.get(*id).is_some_and(|before| before != trigger);
        last.insert(id.to_string(), trigger.clone());
        if !changed {
            continue;
        }
        let Some(key) = qt_key(trigger) else { continue };
        let free: bool = accel
            .call("globalShortcutAvailable", &((vec![key],), KDE_COMPONENT))
            .unwrap_or(false);
        followed.insert(*id);
        if !free {
            info!("KDE: {trigger} is another shortcut's; {id} keeps its key");
            status(id, "taken", None);
            continue;
        }
        let action = vec![KDE_COMPONENT, *id, KDE_COMPONENT_NAME, *description];
        match accel.call::<_, _, ()>("setForeignShortcutKeys", &(action, vec![(vec![key],)])) {
            Ok(()) => {
                info!("KDE: {id} set to {trigger}, as in the meter's Settings");
                status(id, "ok", None);
            }
            Err(e) => {
                warn!("KDE: could not set {id} to {trigger}: {e}");
                followed.remove(id);
            }
        }
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_vec(&last) {
        let _ = std::fs::write(&path, json);
    }
    followed
}

/// KDE's global shortcuts service.
fn kde_accel(connection: &Connection) -> zbus::Result<Proxy<'static>> {
    zbus::blocking::proxy::Builder::new(connection)
        .destination("org.kde.kglobalaccel")?
        .path("/kglobalaccel")?
        .interface("org.kde.KGlobalAccel")?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
}

/// A trigger (`CTRL+ALT+r`, `ALT+KP_Subtract`) as Qt's key code, as
/// kglobalaccel takes keys: the key with its modifier bits.
fn qt_key(trigger: &str) -> Option<i32> {
    const SHIFT: i32 = 0x0200_0000;
    const CTRL: i32 = 0x0400_0000;
    const ALT: i32 = 0x0800_0000;
    const META: i32 = 0x1000_0000;
    const KEYPAD: i32 = 0x2000_0000;
    let mut mods = 0;
    let mut key = None;
    for part in trigger.split('+') {
        match part {
            "CTRL" => mods |= CTRL,
            "ALT" => mods |= ALT,
            "SHIFT" => mods |= SHIFT,
            "LOGO" => mods |= META,
            k => key = Some(k),
        }
    }
    let key = key?;
    let code = match key {
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphabetic() => i32::from(k.as_bytes()[0].to_ascii_uppercase()),
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_digit() => i32::from(k.as_bytes()[0]),
        k if k.starts_with('F') && k[1..].parse::<i32>().is_ok_and(|n| (1..=35).contains(&n)) => {
            0x0100_0030 + k[1..].parse::<i32>().ok()? - 1
        }
        k if k.starts_with("KP_") => {
            let rest = &k[3..];
            let c = match rest {
                d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => i32::from(d.as_bytes()[0]),
                "Multiply" => 0x2a,
                "Add" => 0x2b,
                "Subtract" => 0x2d,
                "Decimal" => 0x2e,
                "Divide" => 0x2f,
                _ => return None,
            };
            KEYPAD | c
        }
        "BackSpace" => 0x0100_0003,
        "Tab" => 0x0100_0001,
        "Return" => 0x0100_0004,
        "Escape" => 0x0100_0000,
        "space" => 0x20,
        "Page_Up" => 0x0100_0016,
        "Page_Down" => 0x0100_0017,
        "End" => 0x0100_0011,
        "Home" => 0x0100_0010,
        "Left" => 0x0100_0012,
        "Up" => 0x0100_0013,
        "Right" => 0x0100_0014,
        "Down" => 0x0100_0015,
        "Insert" => 0x0100_0006,
        "Delete" => 0x0100_0007,
        "Pause" => 0x0100_0008,
        "Scroll_Lock" => 0x0100_0026,
        "semicolon" => 0x3b,
        "equal" => 0x3d,
        "comma" => 0x2c,
        "minus" => 0x2d,
        "period" => 0x2e,
        "slash" => 0x2f,
        "grave" => 0x60,
        "bracketleft" => 0x5b,
        "backslash" => 0x5c,
        "bracketright" => 0x5d,
        "apostrophe" => 0x27,
        _ => return None,
    };
    Some(mods | code)
}

/// The portal session, for `configure`.
fn session_slot() -> &'static Mutex<Option<(Connection, String)>> {
    static SLOT: std::sync::OnceLock<Mutex<Option<(Connection, String)>>> = std::sync::OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Ask the portal to show its settings for our shortcuts (GlobalShortcuts
/// version 2, ConfigureShortcuts).
fn configure() -> zbus::Result<()> {
    let Some((connection, session)) = session_slot().lock().unwrap_or_else(|p| p.into_inner()).clone() else {
        return Err(zbus::Error::Failure("no portal session".into()));
    };
    let portal = proxy(&connection, PORTAL_PATH, SHORTCUTS)?;
    let session_path = ObjectPath::try_from(session.as_str())?;
    let options: HashMap<&str, Value> = HashMap::new();
    portal.call::<_, _, ()>("ConfigureShortcuts", &(&session_path, "", options))
}

/// Hyprland binds nothing on its own: its portal takes no suggested keys, and
/// the user would have to add a `global` bind for each shortcut. So on
/// Hyprland the meter adds them itself, at run time through `hyprctl`, for
/// this session only (a config reload drops them; the next start adds them
/// again). A key combination that is already bound, by the user or by an
/// earlier start, is left alone, so nothing of theirs is shadowed and nothing
/// fires twice.
fn hyprland_bind(wanted: &[(&'static str, &'static str, Option<String>)], status: &dyn Fn(&str, &str, Option<&str>)) {
    use std::process::Command;
    let run = |args: &[&str]| -> Option<String> {
        let out = Command::new("hyprctl").args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    // The ids as Hyprland filed them (`appid:shortcut`): the app id part is
    // the portal's to choose, so read it rather than assume it.
    let Some(listed) = run(&["globalshortcuts", "-j"]) else {
        warn!("Hyprland: hyprctl globalshortcuts failed; bind the meter's shortcuts by hand");
        return;
    };
    let listed: Vec<serde_json::Value> = serde_json::from_str(&listed).unwrap_or_default();
    // Each bind's keys, and what it runs (`global` and its shortcut's name).
    let existing: Vec<(u64, String, String)> = run(&["binds", "-j"])
        .and_then(|s| serde_json::from_str::<Vec<serde_json::Value>>(&s).ok())
        .unwrap_or_default()
        .iter()
        .map(|b| {
            let runs = format!(
                "{} {}",
                b.get("dispatcher").and_then(|d| d.as_str()).unwrap_or(""),
                b.get("arg").and_then(|a| a.as_str()).unwrap_or("")
            );
            (
                b.get("modmask").and_then(|m| m.as_u64()).unwrap_or(0),
                b.get("key").and_then(|k| k.as_str()).unwrap_or("").to_lowercase(),
                runs,
            )
        })
        .collect();

    for (id, description, trigger) in wanted {
        let Some(trigger) = trigger else { continue };
        let Some(name) = listed.iter().find_map(|s| {
            let name = s.get("name").and_then(|n| n.as_str())?;
            let ours = name.ends_with(&format!(":{id}"))
                && s.get("description").and_then(|d| d.as_str()) == Some(*description);
            ours.then(|| name.to_string())
        }) else {
            continue;
        };
        let Some((mods, key)) = hyprland_keys(trigger) else { continue };
        if let Some((_, _, runs)) = existing.iter().find(|(m, k, _)| *m == mods.mask && *k == key.to_lowercase()) {
            // Ours, from an earlier start this session: it works.
            if runs.trim() == format!("global {name}") {
                status(id, "ok", Some(trigger.as_str()));
            } else {
                info!("Hyprland: {} is already bound; left for {name}", trigger);
                status(id, "taken", None);
            }
            continue;
        }
        // Lua config (current Hyprland) first, then the hyprlang `keyword`.
        let lua = format!(
            "hl.bind(\"{}\", hl.dsp.global(\"{}\"))",
            mods.plus_joined(&key),
            name
        );
        let ok = run(&["eval", &lua]).is_some_and(|s| s.trim() == "ok")
            || run(&["keyword", "bind", &format!("{}, {}, global, {}", mods.space_joined(), key, name)])
                .is_some_and(|s| s.trim() == "ok");
        status(id, if ok { "ok" } else { "taken" }, ok.then_some(trigger.as_str()));
        if ok {
            info!("Hyprland: bound {trigger} to {name}");
        } else {
            warn!("Hyprland: could not bind {trigger} to {name}; bind it by hand");
        }
    }
}

/// A trigger's modifiers, as Hyprland names and masks them.
struct HyprMods {
    names: Vec<&'static str>,
    mask: u64,
}

impl HyprMods {
    fn plus_joined(&self, key: &str) -> String {
        let mut parts: Vec<&str> = self.names.clone();
        parts.push(key);
        parts.join(" + ")
    }
    fn space_joined(&self) -> String {
        self.names.join(" ")
    }
}

/// `CTRL+ALT+r` as Hyprland binds it: its modifier names and mask (SHIFT 1,
/// CTRL 4, ALT 8, SUPER 64) and the key.
fn hyprland_keys(trigger: &str) -> Option<(HyprMods, String)> {
    let mut mods = HyprMods { names: Vec::new(), mask: 0 };
    let mut key = None;
    for part in trigger.split('+') {
        match part {
            "CTRL" => {
                mods.names.push("CTRL");
                mods.mask |= 4;
            }
            "ALT" => {
                mods.names.push("ALT");
                mods.mask |= 8;
            }
            "SHIFT" => {
                mods.names.push("SHIFT");
                mods.mask |= 1;
            }
            "LOGO" => {
                mods.names.push("SUPER");
                mods.mask |= 64;
            }
            k => key = Some(k.to_string()),
        }
    }
    Some((mods, key?))
}

/// A proxy on the portal that never reads properties: none are used, and a
/// Request object does not exist until the call that makes it.
fn proxy<'a>(connection: &Connection, path: &'a str, interface: &'a str) -> zbus::Result<Proxy<'a>> {
    zbus::blocking::proxy::Builder::new(connection)
        .destination(PORTAL)?
        .path(path)?
        .interface(interface)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
}

/// Call a portal method that answers through a Request object, and wait for
/// its Response. The Request's path is known before the call (the sender's
/// unique name and the token), so its signal is subscribed first and cannot
/// be missed.
fn request<B>(
    connection: &Connection,
    portal: &Proxy<'_>,
    token: &str,
    method: &str,
    body: &B,
    sent: impl FnOnce(),
) -> zbus::Result<(u32, HashMap<String, OwnedValue>)>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let sender = connection
        .unique_name()
        .map(|n| n.as_str().trim_start_matches(':').replace('.', "_"))
        .ok_or_else(|| zbus::Error::Failure("no unique bus name".into()))?;
    let path = format!("{PORTAL_PATH}/request/{sender}/{token}");
    let request = proxy(connection, &path, "org.freedesktop.portal.Request")?;
    let mut responses = request.receive_signal("Response")?;
    let _handle: zbus::zvariant::OwnedObjectPath = portal.call(method, body)?;
    // The portal has checked the caller by now; only the answer is awaited.
    sent();
    let message = responses
        .next()
        .ok_or_else(|| zbus::Error::Failure(format!("{method}: no response")))?;
    message.body().deserialize::<(u32, HashMap<String, OwnedValue>)>()
}

#[cfg(test)]
mod tests {
    use super::{hyprland_keys, plugin_shortcut_id, plugin_shortcut_ok, qt_key, trigger, x11_keys};

    #[test]
    fn kde_reads_a_trigger_as_qts_key_code() {
        assert_eq!(qt_key("CTRL+ALT+r"), Some(0x0400_0000 | 0x0800_0000 | 0x52));
        assert_eq!(qt_key("ALT+KP_Subtract"), Some(0x0800_0000 | 0x2000_0000 | 0x2d));
        assert_eq!(qt_key("CTRL+ALT+Up"), Some(0x0400_0000 | 0x0800_0000 | 0x0100_0013));
        assert_eq!(qt_key("LOGO+SHIFT+F5"), Some(0x1000_0000 | 0x0200_0000 | 0x0100_0034));
        assert_eq!(qt_key("CTRL+semicolon"), Some(0x0400_0000 | 0x3b));
        assert_eq!(qt_key("CTRL+ALT"), None);
    }

    #[test]
    fn x11_reads_a_trigger_as_its_masks_and_key_name() {
        use x11_dl::xlib;
        assert_eq!(x11_keys("CTRL+ALT+r"), Some((xlib::ControlMask | xlib::Mod1Mask, "r".to_string())));
        assert_eq!(x11_keys("LOGO+SHIFT+F5"), Some((xlib::Mod4Mask | xlib::ShiftMask, "F5".to_string())));
        assert_eq!(x11_keys("KP_1"), Some((0, "KP_1".to_string())));
        assert_eq!(x11_keys("CTRL+ALT"), None);
    }

    #[test]
    fn a_plugins_hotkey_is_filed_without_colons() {
        assert_eq!(plugin_shortcut_id("plugin:cooldowns:next-preset").as_deref(), Some("plugin.cooldowns.next-preset"));
        assert_eq!(plugin_shortcut_id("reload"), None);
        assert_eq!(plugin_shortcut_id("plugin:Bad:x"), None);
        assert!(plugin_shortcut_ok("plugin.a.b"));
        assert!(!plugin_shortcut_ok("plugin.a"));
        assert!(!plugin_shortcut_ok("plugin.a.b c"));
        assert!(!plugin_shortcut_ok("reset"));
    }

    #[test]
    fn hyprland_reads_a_trigger_as_its_modifiers_and_key() {
        let (mods, key) = hyprland_keys("CTRL+ALT+r").unwrap();
        assert_eq!((mods.mask, key.as_str()), (12, "r"));
        assert_eq!(mods.plus_joined(&key), "CTRL + ALT + r");
        assert_eq!(mods.space_joined(), "CTRL ALT");
        let (mods, key) = hyprland_keys("LOGO+SHIFT+F5").unwrap();
        assert_eq!((mods.mask, key.as_str()), (65, "F5"));
        assert!(hyprland_keys("CTRL+ALT").is_none());
    }

    #[test]
    fn triggers_read_as_the_shortcuts_spec_writes_them() {
        assert_eq!(trigger(0x0002 | 0x0001, 0x52).as_deref(), Some("CTRL+ALT+r"));
        assert_eq!(trigger(0x0002 | 0x0001, 0x26).as_deref(), Some("CTRL+ALT+Up"));
        assert_eq!(trigger(0x0002 | 0x0004, 0x74).as_deref(), Some("CTRL+SHIFT+F5"));
        assert_eq!(trigger(0x0008, 0x31).as_deref(), Some("LOGO+1"));
        assert_eq!(trigger(0x0002, 0xBA).as_deref(), Some("CTRL+semicolon"));
        assert_eq!(trigger(0x0001, 0x61).as_deref(), Some("ALT+KP_1"));
        assert_eq!(trigger(0, 0x7C).as_deref(), Some("F13"));
        assert_eq!(trigger(0, 0xDC).as_deref(), Some("backslash"));
        // A key Settings won't save (Print Screen): no suggestion.
        assert_eq!(trigger(0x0002, 0x2C), None);
    }
}
