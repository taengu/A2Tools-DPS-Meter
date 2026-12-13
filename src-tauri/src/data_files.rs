//! The meter's data files (`src/data`), read from where a build has them.
//!
//! The translations (`i18n/…`, 20 MB) ship once, inside the pages built into
//! the app (`dist/i18n`, which the pages read too), not again beside it in
//! the data folder: two copies were about 1.6 MB of every download. So a
//! translation is read from the built-in pages when the app has them
//! (`set_embedded`, at start), else from the data folder: a development run
//! (the pages served by Vite, none built in) has `src/data` itself, and the
//! Arch package's data folder never had them removed. The other data files
//! (`dot_skill_ids.json`, `abnormals.json`, …) are in the data folder, and
//! a few small tables are compiled in (`table`).
//!
//! A game-data update (`crate::game_data`, 2.1.25 on) can stand in for any of
//! them: a signed set of newer copies, downloaded between releases and checked
//! again at every start. Once one is in place (`set_updated`) its files are
//! read first, each checked against its signed hash on every read; a file the
//! update has no copy of, or whose copy no longer matches, is read as built.
//!
//! No Tauri here: the parser this serves is compiled to WebAssembly too, and
//! the log service, which never has an update, reads only what is built in.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use parking_lot::RwLock;
use sha2::{Digest, Sha256};

type Embedded = Box<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;
static EMBEDDED: OnceLock<Embedded> = OnceLock::new();

/// How to read one of the app's built-in files by its path (`i18n/ui/en.json`).
pub fn set_embedded(read: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static) {
    let _ = EMBEDDED.set(Box::new(read));
}

/// The serial of the data this build was made with (`src/data/data_version.json`).
/// A game-data update is taken only when its serial is higher, so a
/// download is never older than what the meter already has.
pub fn bundled_serial() -> u64 {
    static SERIAL: OnceLock<u64> = OnceLock::new();
    *SERIAL.get_or_init(|| {
        #[derive(serde::Deserialize)]
        struct Version {
            serial: u64,
        }
        serde_json::from_str::<Version>(include_str!("../../src/data/data_version.json"))
            .map(|v| v.serial)
            .unwrap_or(0)
    })
}

/// A verified game-data update in place: for each data file it has a newer
/// copy of (`dot_skill_ids.json`, `i18n/npcs/en.json`), where that copy is and
/// its SHA-256 (hex) from the signed index.
#[derive(Debug, Clone, Default)]
pub struct Updated {
    pub serial: u64,
    files: HashMap<String, (PathBuf, String)>,
}

impl Updated {
    pub fn new(serial: u64, files: HashMap<String, (PathBuf, String)>) -> Self {
        Self { serial, files }
    }

    /// The data files it has copies of.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    pub fn has(&self, rel: &str) -> bool {
        self.files.contains_key(rel.trim_start_matches('/'))
    }

    /// `rel`'s updated copy, if there is one and it still has its signed hash.
    pub fn read(&self, rel: &str) -> Option<Vec<u8>> {
        let (path, hash) = self.files.get(rel.trim_start_matches('/'))?;
        let bytes = std::fs::read(path).ok()?;
        if sha256_hex(&bytes).eq_ignore_ascii_case(hash) {
            Some(bytes)
        } else {
            tracing::warn!("Game data: {rel} no longer matches its signed hash; reading the built-in copy");
            None
        }
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

static UPDATED: RwLock<Option<Arc<Updated>>> = RwLock::new(None);

/// Put a verified update in place (None: back to the built-in data only).
/// What reads after this reads it; tables parsed once (`table`) keep what they
/// read until the next start.
pub fn set_updated(updated: Option<Arc<Updated>>) {
    *UPDATED.write() = updated;
}

/// The update in place, if any.
pub fn updated() -> Option<Arc<Updated>> {
    UPDATED.read().clone()
}

/// `rel`'s copy from the update in place, if it has a good one.
pub fn read_updated(rel: &str) -> Option<Vec<u8>> {
    updated()?.read(rel)
}

/// The data file at `rel` as built, ignoring any update: a translation from
/// the built-in pages first, then from `data_dir`.
pub fn read_bundled_bytes(data_dir: Option<&Path>, rel: &str) -> Option<Vec<u8>> {
    let rel = rel.trim_start_matches('/');
    static SAID: std::sync::Once = std::sync::Once::new();
    if rel.starts_with("i18n/") {
        if let Some(bytes) = EMBEDDED.get().and_then(|read| read(rel)) {
            SAID.call_once(|| tracing::info!("Translations: built into the app"));
            return Some(bytes);
        }
    }
    let bytes = std::fs::read(data_dir?.join(rel)).ok();
    if bytes.is_some() && rel.starts_with("i18n/") {
        SAID.call_once(|| tracing::info!("Translations: from the data folder"));
    }
    bytes
}

/// The data file at `rel` (`i18n/skills/en.json`, `abnormals.json`): the game
/// data update's copy when there is a good one, else a translation from the
/// built-in pages, then from `data_dir`.
pub fn read(data_dir: Option<&Path>, rel: &str) -> Option<String> {
    let rel = rel.trim_start_matches('/');
    if let Some(bytes) = read_updated(rel) {
        if let Ok(text) = String::from_utf8(bytes) {
            return Some(text);
        }
    }
    String::from_utf8(read_bundled_bytes(data_dir, rel)?).ok()
}

/// A table compiled into the meter (`bundled`, the `include_str!` of
/// `src/data/<rel>`), read from the game-data update instead when it has a
/// copy that parses. Parsed once by its caller, at first use. None when
/// neither parses.
pub fn table<T: serde::de::DeserializeOwned>(rel: &str, bundled: &str) -> Option<T> {
    if let Some(bytes) = read_updated(rel) {
        match serde_json::from_slice(&bytes) {
            Ok(table) => return Some(table),
            Err(e) => tracing::warn!("Game data: {rel} did not parse ({e}); reading the built-in copy"),
        }
    }
    serde_json::from_str(bundled).ok()
}

/// Whether the translations can be read at all (built in, or in `data_dir`).
pub fn has_translations(data_dir: Option<&Path>) -> bool {
    read(data_dir, "i18n/ui/en.json").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_translation_comes_from_the_folder_when_none_is_built_in() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/data");
        // The tests' process has no pages built in.
        let ui = read(Some(&dir), "i18n/ui/en.json").expect("the source tree's");
        assert!(ui.contains("\"settings\""));
        assert!(read(Some(&dir), "/dot_skill_ids.json").is_some(), "a leading slash is fine");
        assert!(read(None, "i18n/ui/en.json").is_none() || EMBEDDED.get().is_some());
    }

    #[test]
    fn the_bundled_serial_is_read() {
        assert!(bundled_serial() >= 2026121400, "src/data/data_version.json");
    }

    /// An update's copy is read while it has its hash; changed on disk, the
    /// built-in copy is read instead.
    #[test]
    fn an_updated_copy_is_read_only_while_it_matches() {
        let dir = std::env::temp_dir().join(format!("a2-data-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.json");
        std::fs::write(&file, b"[1,2]").unwrap();
        let mut files = HashMap::new();
        files.insert("t.json".to_string(), (file.clone(), sha256_hex(b"[1,2]")));
        let updated = Updated::new(5, files);
        assert_eq!(updated.read("t.json").as_deref(), Some(&b"[1,2]"[..]));
        assert_eq!(updated.read("/t.json").as_deref(), Some(&b"[1,2]"[..]));
        assert!(updated.read("other.json").is_none());
        std::fs::write(&file, b"[1,3]").unwrap();
        assert!(updated.read("t.json").is_none(), "changed after it was checked");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
