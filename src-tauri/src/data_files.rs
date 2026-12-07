//! The meter's data files (`src/data`), read from where a build has them.
//!
//! The translations (`i18n/…`, 20 MB) ship once, inside the pages built into
//! the app (`dist/i18n`, which the pages read too), not again beside it in
//! the data folder: two copies were about 1.6 MB of every download. So a
//! translation is read from the built-in pages when the app has them
//! (`set_embedded`, at start), else from the data folder: a development run
//! (the pages served by Vite, none built in) has `src/data` itself, and the
//! Arch package's data folder never had them removed. The other data files
//! (`dot_skill_ids.json`, `abnormals.json`, …) are in the data folder.
//!
//! No Tauri here: the parser this serves is compiled to WebAssembly too.

use std::path::Path;
use std::sync::OnceLock;

type Embedded = Box<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;
static EMBEDDED: OnceLock<Embedded> = OnceLock::new();

/// How to read one of the app's built-in files by its path (`i18n/ui/en.json`).
pub fn set_embedded(read: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static) {
    let _ = EMBEDDED.set(Box::new(read));
}

/// The data file at `rel` (`i18n/skills/en.json`, `abnormals.json`): a
/// translation from the built-in pages first, then from `data_dir`.
pub fn read(data_dir: Option<&Path>, rel: &str) -> Option<String> {
    let rel = rel.trim_start_matches('/');
    static SAID: std::sync::Once = std::sync::Once::new();
    if rel.starts_with("i18n/") {
        if let Some(bytes) = EMBEDDED.get().and_then(|read| read(rel)) {
            SAID.call_once(|| tracing::info!("Translations: built into the app"));
            return String::from_utf8(bytes).ok();
        }
    }
    let text = std::fs::read_to_string(data_dir?.join(rel)).ok();
    if text.is_some() && rel.starts_with("i18n/") {
        SAID.call_once(|| tracing::info!("Translations: from the data folder"));
    }
    text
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
}
