//! The meter's own threads as the OS sees them, for the stall watchdog
//! (`logging::watchdog`). Not read here: the watchdog says which part stopped
//! without it.

use std::path::PathBuf;

/// One line per thread (name, state, what it waits in), when the OS can say.
pub fn snapshot() -> Option<String> {
    None
}

/// A folder kept in memory, which a stalled disk can't hold up; none here, so
/// the watchdog writes beside the debug log.
pub fn volatile_dir() -> Option<PathBuf> {
    None
}

/// The watchdog's report file, to read (`append` false) or add to, only if
/// it is a plain file (not a link, folder or device).
pub fn open_report(path: &std::path::Path, append: bool) -> Option<std::fs::File> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if !meta.file_type().is_file() {
            return None;
        }
    }
    let mut options = std::fs::OpenOptions::new();
    if append {
        options.create(true).append(true);
    } else {
        options.read(true);
    }
    options.open(path).ok()
}
