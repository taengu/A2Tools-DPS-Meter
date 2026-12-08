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
