//! Crash dumps (see the Windows version): Windows Error Reporting keeps them
//! there. Not offered here; the switch is hidden.

pub fn supported() -> bool {
    false
}

pub fn enabled() -> bool {
    false
}

pub fn keeps_dumps() -> bool {
    false
}

pub fn complete_at_start() -> bool {
    false
}

pub fn set(_on: bool) -> Result<bool, String> {
    Err("crash dumps are kept on Windows only".into())
}

pub fn elevated_request() -> Option<i32> {
    None
}

pub fn newest() -> Option<(std::path::PathBuf, std::time::SystemTime)> {
    None
}
