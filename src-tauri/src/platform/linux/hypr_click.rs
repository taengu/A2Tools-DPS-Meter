//! Click-through on Hyprland (#242).
//!
//! Elsewhere the meter lets clicks through by its windows' input regions
//! (`window::click_through_except`): a window takes the mouse only over the
//! parts it keeps (the lock button, a widget's icons). Hyprland picks the
//! window under the pointer by its box alone (`ViewHitTester::windowAt`, 0.57),
//! and when the point is outside the window's input region it gives the
//! pointer to the window's main surface anyway (`InputManager::
//! mouseMoveUnified`). So a locked overlay still took the clicks over it:
//! on native Wayland they went to the meter, which did nothing with them; through
//! XWayland the X server still sent them on to the game below by the input
//! shape, but Hyprland had focused the meter's window, and the game, its focus
//! taken at each click, went black for a second or two on a player's NVIDIA
//! laptop.
//!
//! A window Hyprland may not focus (its `no_focus` property) is skipped by
//! that pick, so the pointer and the click go to the window below. So here a
//! window that takes no clicks gets `no_focus`, and one that keeps a part
//! gets it except while the pointer is over that part: the pointer is asked
//! of Hyprland (`cursorpos`), as on Windows the meter watches it.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Where a window takes the mouse: `(x, y, width, height)` as fractions of
/// the window's size, so Hyprland's own scale doesn't matter.
pub(super) type Part = (f64, f64, f64, f64);

/// Where a window wants the mouse.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Wants {
    Everywhere,
    Nowhere,
    Only(Vec<Part>),
}

/// The windows' wishes, by title (the meter's windows have one each).
fn wishes() -> &'static Mutex<HashMap<String, Wants>> {
    static WISHES: OnceLock<Mutex<HashMap<String, Wants>>> = OnceLock::new();
    WISHES.get_or_init(Default::default)
}

/// A window titled `title` wants the mouse as `wants`. Nothing but on Hyprland.
pub(super) fn note(title: &str, wants: Wants) {
    if !super::process::is_hyprland() {
        return;
    }
    let changed = wishes().lock().unwrap_or_else(|p| p.into_inner()).insert(title.to_string(), wants.clone()) != Some(wants.clone());
    if changed {
        tracing::debug!(target: "windows", "{title}: on Hyprland, {wants:?}");
    }
    spawn_watch();
}

/// How often the pointer is asked while a window keeps a part, and how often
/// the windows are looked at otherwise.
const POINTER_EVERY: Duration = Duration::from_millis(40);
const IDLE_EVERY: Duration = Duration::from_millis(250);
/// How long Hyprland's list of windows is used before it is asked again.
const CLIENTS_FOR: Duration = Duration::from_millis(500);

fn spawn_watch() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new().name("hyprland-click".into()).spawn(|| {
        // no_focus as last set, by window address: a window shown again is a
        // new one to Hyprland, and starts focusable.
        let mut set: HashMap<String, bool> = HashMap::new();
        let mut clients: Vec<Client> = Vec::new();
        let mut clients_at = Instant::now() - CLIENTS_FOR;
        loop {
            let wishes = wishes().lock().unwrap_or_else(|p| p.into_inner()).clone();
            let pointer_needed = wishes.values().any(|w| matches!(w, Wants::Only(_)));
            std::thread::sleep(if pointer_needed { POINTER_EVERY } else { IDLE_EVERY });
            // Nothing to let through and nothing set: Hyprland isn't asked.
            if wishes.values().all(|w| *w == Wants::Everywhere) && !set.values().any(|&on| on) {
                continue;
            }
            if clients_at.elapsed() >= CLIENTS_FOR {
                if let Some(list) = request("j/clients").and_then(|s| serde_json::from_str(&s).ok()) {
                    clients = own_clients(&list, std::process::id());
                    set.retain(|address, _| clients.iter().any(|c| &c.address == address));
                }
                clients_at = Instant::now();
            }
            let pointer = if pointer_needed { request("j/cursorpos").and_then(|s| cursor_from(&s)) } else { None };
            for client in &clients {
                let Some(wants) = wishes.get(&client.title) else { continue };
                let no_focus = no_focus_for(wants, client, pointer);
                if set.get(&client.address).copied().unwrap_or(false) == no_focus {
                    continue;
                }
                // Kept as set even when refused (a Hyprland without it), so it
                // isn't asked again at every look.
                set.insert(client.address.clone(), no_focus);
                if set_no_focus(&client.address, no_focus) {
                    tracing::debug!(target: "windows", "{}: no_focus {} (Hyprland)", client.title, no_focus as u8);
                } else {
                    tracing::debug!(target: "windows", "{}: Hyprland refused no_focus {}", client.title, no_focus as u8);
                }
            }
        }
    });
}

/// One of the meter's windows as Hyprland lists it: its address, and its box
/// in Hyprland's layout coordinates (where `cursorpos` is).
#[derive(Clone, Debug, PartialEq)]
struct Client {
    address: String,
    title: String,
    at: (f64, f64),
    size: (f64, f64),
}

/// The meter's (process `pid`) mapped windows in `j/clients`' list.
fn own_clients(list: &serde_json::Value, pid: u32) -> Vec<Client> {
    let pair = |v: &serde_json::Value| Some((v.get(0)?.as_f64()?, v.get(1)?.as_f64()?));
    list.as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["pid"].as_u64() == Some(u64::from(pid)) && c["mapped"].as_bool() != Some(false))
        .filter_map(|c| {
            Some(Client {
                address: c["address"].as_str()?.to_string(),
                title: c["title"].as_str()?.to_string(),
                at: pair(&c["at"])?,
                size: pair(&c["size"])?,
            })
        })
        .collect()
}

/// `j/cursorpos`' answer: `{"x": 812, "y": 455}`.
fn cursor_from(answer: &str) -> Option<(f64, f64)> {
    let v: serde_json::Value = serde_json::from_str(answer).ok()?;
    Some((v["x"].as_f64()?, v["y"].as_f64()?))
}

/// Whether Hyprland should let the pointer through `client`: always for one
/// that takes no clicks, never for one that takes them everywhere, and for
/// one that keeps parts unless the pointer is over one (unknown: through).
fn no_focus_for(wants: &Wants, client: &Client, pointer: Option<(f64, f64)>) -> bool {
    match wants {
        Wants::Everywhere => false,
        Wants::Nowhere => true,
        Wants::Only(parts) => !pointer.is_some_and(|p| over_a_part(parts, client, p)),
    }
}

fn over_a_part(parts: &[Part], client: &Client, (px, py): (f64, f64)) -> bool {
    let (w, h) = client.size;
    if w <= 0.0 || h <= 0.0 {
        return false;
    }
    let (fx, fy) = ((px - client.at.0) / w, (py - client.at.1) / h);
    parts.iter().any(|&(x, y, pw, ph)| fx >= x && fx < x + pw && fy >= y && fy < y + ph)
}

/// Set a window's `no_focus`. Hyprland 0.57 reads a dispatch as Lua
/// (`hl.dsp.window.set_prop`); before it, `setprop`. It answers "ok" to the
/// one it took.
fn set_no_focus(address: &str, on: bool) -> bool {
    let value = if on { "1" } else { "0" };
    [lua_set_prop(address, value), format!("/dispatch setprop address:{address} no_focus {value}")]
        .iter()
        .any(|command| request(command).is_some_and(|answer| answer.trim() == "ok"))
}

/// `set_no_focus`'s Lua (0.57 on).
fn lua_set_prop(address: &str, value: &str) -> String {
    format!("/dispatch hl.dsp.window.set_prop({{ prop = \"no_focus\", value = \"{value}\", window = \"address:{address}\" }})")
}

/// Hyprland's request socket: `$XDG_RUNTIME_DIR/hypr/<instance>/.socket.sock`
/// (0.40 on), or under /tmp before.
fn socket_paths() -> Vec<std::path::PathBuf> {
    let Some(instance) = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE") else { return Vec::new() };
    let mut paths = Vec::new();
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        paths.push(std::path::Path::new(&runtime).join("hypr").join(&instance).join(".socket.sock"));
    }
    paths.push(std::path::Path::new("/tmp/hypr").join(&instance).join(".socket.sock"));
    paths
}

/// One request to Hyprland, as `hyprctl` sends it (`<flags>/<command>`:
/// `j/clients`, `/dispatch ...`), and its answer.
fn request(command: &str) -> Option<String> {
    let path = socket_paths().into_iter().find(|p| p.exists())?;
    let mut stream = std::os::unix::net::UnixStream::connect(path).ok()?;
    stream.set_read_timeout(Some(Duration::from_millis(500))).ok()?;
    stream.set_write_timeout(Some(Duration::from_millis(500))).ok()?;
    stream.write_all(command.as_bytes()).ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    Some(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> Client {
        Client { address: "0x55c9185331c0".into(), title: "A2Tools DPS Meter".into(), at: (100.0, 200.0), size: (400.0, 100.0) }
    }

    #[test]
    fn a_window_that_takes_no_clicks_lets_them_all_through() {
        assert!(no_focus_for(&Wants::Nowhere, &client(), Some((150.0, 250.0))));
        assert!(!no_focus_for(&Wants::Everywhere, &client(), Some((150.0, 250.0))));
    }

    #[test]
    fn a_kept_part_takes_the_mouse_only_with_the_pointer_over_it() {
        // The lock button: the right tenth of the window's top half.
        let lock = Wants::Only(vec![(0.9, 0.0, 0.1, 0.5)]);
        assert!(!no_focus_for(&lock, &client(), Some((470.0, 210.0))), "over the button");
        assert!(no_focus_for(&lock, &client(), Some((300.0, 250.0))), "over the rows");
        assert!(no_focus_for(&lock, &client(), Some((470.0, 260.0))), "below the button");
        assert!(no_focus_for(&lock, &client(), Some((900.0, 210.0))), "off the window");
        assert!(no_focus_for(&lock, &client(), None), "pointer unknown");
    }

    #[test]
    fn hyprland_lists_the_meters_windows() {
        let list: serde_json::Value = serde_json::from_str(
            r#"[
                {"address":"0x1","title":"A2Tools DPS Meter","pid":42,"mapped":true,"at":[2618,1577],"size":[398,67]},
                {"address":"0x2","title":"AION2","pid":7,"mapped":true,"at":[0,0],"size":[1920,1080]},
                {"address":"0x3","title":"Cooldowns · bar","pid":42,"mapped":false,"at":[0,0],"size":[0,0]}
            ]"#,
        )
        .unwrap();
        assert_eq!(
            own_clients(&list, 42),
            vec![Client { address: "0x1".into(), title: "A2Tools DPS Meter".into(), at: (2618.0, 1577.0), size: (398.0, 67.0) }]
        );
        assert_eq!(cursor_from(r#"{"x": 812, "y": 455}"#), Some((812.0, 455.0)));
        assert_eq!(cursor_from("unknown request"), None);
    }

    #[test]
    fn no_focus_is_set_as_lua_on_0_57() {
        assert_eq!(
            lua_set_prop("0x55c9185331c0", "1"),
            r#"/dispatch hl.dsp.window.set_prop({ prop = "no_focus", value = "1", window = "address:0x55c9185331c0" })"#
        );
    }
}
