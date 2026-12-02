//! Global hotkeys. Parsing the label is OS-neutral; registering it is not, and
//! comes from the OS implementation as `HotkeyManager`.

pub use super::os::hotkeys::{run_helper, HotkeyManager, DEFAULT_ON};

/// One global hotkey: its settings name (`reload`, `toggle`, `lock`,
/// `plugins`, `layout`, or `plugin:<plugin id>:<hotkey id>` for one a plugin
/// declares), the key (Win32 modifier flags and virtual-key code; a key of 0
/// leaves it out) and what it does. `description` is what a desktop that
/// lists the shortcuts shows for a plugin's (Linux); the meter's own have
/// theirs there.
pub struct Binding {
    pub name: String,
    pub description: Option<String>,
    pub mods: u32,
    pub vk: u32,
    pub on_fire: Box<dyn Fn() + Send>,
}

/// The settings name of a plugin's hotkey, as the status map and Settings
/// know it.
pub fn plugin_binding_name(plugin: &str, id: &str) -> String {
    format!("plugin:{plugin}:{id}")
}

/// Parse a hotkey label like "Ctrl+Alt+R" or "Ctrl+Shift+F5" into (modifiers, vk_code).
/// Returns None if the label is empty or unparseable.
///
/// The numbers are Win32's (MOD_* flags and virtual-key codes) because that is
/// what settings have always stored; another OS maps them to its own keys.
pub fn parse_hotkey_label(label: &str) -> Option<(u32, u32)> {
    let label = label.trim();
    if label.is_empty() {
        return None;
    }

    let mut mods: u32 = 0;
    let mut vk: Option<u32> = None;

    for part in label.split('+') {
        let p = part.trim();
        match p.to_lowercase().as_str() {
            "ctrl" | "control" => mods |= 0x0002,
            "alt" => mods |= 0x0001,
            "shift" => mods |= 0x0004,
            "win" | "super" => mods |= 0x0008,
            _ => {
                // Try to parse as a key name
                vk = Some(match p.to_uppercase().as_str() {
                    "BACKSPACE" => 0x08,
                    "TAB" => 0x09,
                    "ENTER" | "RETURN" => 0x0D,
                    "ESC" | "ESCAPE" => 0x1B,
                    "SPACE" => 0x20,
                    "PAGEUP" => 0x21,
                    "PAGEDOWN" => 0x22,
                    "END" => 0x23,
                    "HOME" => 0x24,
                    "LEFT" => 0x25,
                    "UP" => 0x26,
                    "RIGHT" => 0x27,
                    "DOWN" => 0x28,
                    "INSERT" => 0x2D,
                    "DELETE" => 0x2E,
                    "F1" => 0x70, "F2" => 0x71, "F3" => 0x72, "F4" => 0x73,
                    "F5" => 0x74, "F6" => 0x75, "F7" => 0x76, "F8" => 0x77,
                    "F9" => 0x78, "F10" => 0x79, "F11" => 0x7A, "F12" => 0x7B,
                    "PAUSE" => 0x13,
                    "SCROLLLOCK" => 0x91,
                    "NUMMUL" => 0x6A,
                    "NUMADD" => 0x6B,
                    "NUMSUB" => 0x6D,
                    "NUMDOT" => 0x6E,
                    "NUMDIV" => 0x6F,
                    s => match (s, function_or_numpad(s)) {
                        (_, Some(code)) => code,
                        (s, None) if s.len() == 1 => {
                            let ch = s.as_bytes()[0];
                            match ch {
                                b'0'..=b'9' | b'A'..=b'Z' => ch as u32,
                                b';' => 0xBA,
                                b'=' => 0xBB,
                                b',' => 0xBC,
                                b'-' => 0xBD,
                                b'.' => 0xBE,
                                b'/' => 0xBF,
                                b'`' => 0xC0,
                                b'[' => 0xDB,
                                b'\\' => 0xDC,
                                b']' => 0xDD,
                                b'\'' => 0xDE,
                                _ => return None,
                            }
                        }
                        _ => return None,
                    },
                });
            }
        }
    }

    // A key on its own is a binding too (F9): 1 to 3 keys.
    vk.map(|k| (mods, k))
}

/// F13 to F24 and the number pad's digits (`NUM0`), from an upper-cased label
/// part. Settings saves these names (tauriBridge.js, _buildHotkeyLabel). Up to
/// 2.1.7 it saved a number pad key as the character of its code ("a" for
/// Num1, which then bound A) and a punctuation key as one this could not
/// read, which fell back to the default key while Settings showed the key
/// pressed.
fn function_or_numpad(s: &str) -> Option<u32> {
    if let Some(n) = s.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        return (13..=24).contains(&n).then(|| 0x70 + n - 1);
    }
    let digit = s.strip_prefix("NUM")?;
    if digit.len() != 1 {
        return None;
    }
    digit.parse::<u32>().ok().map(|d| 0x60 + d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_binding_is_one_to_three_keys() {
        assert_eq!(parse_hotkey_label("F9"), Some((0, 0x78)));
        assert_eq!(parse_hotkey_label("Alt+R"), Some((0x0001, 0x52)));
        assert_eq!(parse_hotkey_label("Ctrl+Alt+Up"), Some((0x0003, 0x26)));
        assert_eq!(parse_hotkey_label("Win+Shift+L"), Some((0x000C, 0x4C)));
        assert_eq!(parse_hotkey_label("Ctrl+Alt"), None);
        assert_eq!(parse_hotkey_label(""), None);
    }

    #[test]
    fn number_pad_punctuation_and_more_function_keys() {
        assert_eq!(parse_hotkey_label("Num1"), Some((0, 0x61)));
        assert_eq!(parse_hotkey_label("Ctrl+Num0"), Some((0x0002, 0x60)));
        assert_eq!(parse_hotkey_label("NumAdd"), Some((0, 0x6B)));
        assert_eq!(parse_hotkey_label("NumDiv"), Some((0, 0x6F)));
        assert_eq!(parse_hotkey_label("Alt+-"), Some((0x0001, 0xBD)));
        assert_eq!(parse_hotkey_label("Ctrl+="), Some((0x0002, 0xBB)));
        assert_eq!(parse_hotkey_label("`"), Some((0, 0xC0)));
        assert_eq!(parse_hotkey_label("Shift+\\"), Some((0x0004, 0xDC)));
        assert_eq!(parse_hotkey_label("F13"), Some((0, 0x7C)));
        assert_eq!(parse_hotkey_label("F24"), Some((0, 0x87)));
        assert_eq!(parse_hotkey_label("Pause"), Some((0, 0x13)));
        assert_eq!(parse_hotkey_label("F25"), None);
        assert_eq!(parse_hotkey_label("Num12"), None);
        // What Settings saved for an OEM key up to 2.1.7: still refused.
        assert_eq!(parse_hotkey_label("Ctrl+\u{c0}"), None);
    }
}
