//! Game-data updates: newer data tables (skill and NPC names, boss and
//! dungeon tables, the DoT list, …) between meter releases (2.1.25 on).
//!
//! The update manifest (`latest-v2.json`, signed) says which data serial is
//! out (`dataSerial`). When that is newer than what the meter has, the meter
//! reads the data index and its signature, checks it with the update key
//! (the manifest's: whoever holds it can already ship the meter itself), and
//! downloads only the files that differ from what it has:
//!
//!   https://cdn.a2tools.app/data/<serial>/index.json      a set's index, signed
//!   https://cdn.a2tools.app/data/<serial>/index.json.sig  its signature, hex
//!   https://cdn.a2tools.app/data/index.json (+ .sig)      the newest set's,
//!                                         read only by a debug build's check
//!   https://cdn.a2tools.app/data/files/<sha256>.gz        a file, gzipped,
//!                                         named by the SHA-256 of its text
//!
//! Apart from that newest copy, nothing published there changes once up (a
//! new set is a new serial, a changed file a new name), so the CDN may keep
//! it as long as it likes, and a file sets have in common is uploaded once.
//!
//! The index (`tools/publish-game-data.mjs`) names every updatable file of
//! `src/data` with its hash and size, a `serial` and the oldest meter that
//! reads it (`minMeter`). It is taken only when it is newer than both the
//! data the meter was built with (`data_files::bundled_serial`) and any index
//! taken before (anti-rollback), and when this meter is not older than
//! `minMeter`. Each file must match its hash and parse; only then is the set
//! put in place, all at once: written to a staging folder, renamed, and named
//! in `active.json`. Anything that fails leaves the data as it was.
//!
//! The set lives in the meter's data folder, which is the player's to write,
//! so every start checks it again (signature, serials, every file's hash)
//! before using it, and every read checks the file's hash again
//! (`data_files::Updated`). A meter of another version drops it: a new
//! release brings its own data, and a newer set is downloaded again against
//! that.
//!
//! What a set changes, and when: the skill and NPC names (the meter's rows,
//! boss detection) and the pages' dictionaries at once; the rest (the DoT
//! list, buff stacks, the tables parsed once) from the next start.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::data_files::{self, Updated, sha256_hex};

const BASE_URL: &str = "https://cdn.a2tools.app/data";
/// The index format this meter reads.
const FORMAT: u32 = 1;
const MAX_INDEX: usize = 256 * 1024;
const MAX_SIGNATURE: usize = 1024;
/// The largest data file taken (the biggest, an NPC table, is 1.5 MB).
const MAX_FILE: u64 = 8 * 1024 * 1024;
/// All of a set's files together.
const MAX_SET: u64 = 64 * 1024 * 1024;
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// The data files an update may replace: the game's tables and their names,
/// never the meter's own UI text, which goes with its code.
const UPDATABLE_FILES: &[&str] = &[
    "abnormals.json",
    "boss_skills.json",
    "dot_skill_ids.json",
    "dungeon_bosses.json",
    "open_world_maps.json",
    "player_summon_npcs.json",
    "resource_restore_skills.json",
    "servers.json",
    "skill_icons.json",
    "stat_names.json",
];
const UPDATABLE_DIRS: &[&str] = &["i18n/abnormals/", "i18n/dungeons/", "i18n/npcs/", "i18n/skills/", "i18n/specialities/"];

/// Whether an update may carry `rel`: a listed file, or a plain `.json` name
/// in a listed folder.
pub fn updatable(rel: &str) -> bool {
    if UPDATABLE_FILES.contains(&rel) {
        return true;
    }
    UPDATABLE_DIRS.iter().any(|dir| {
        rel.strip_prefix(dir).is_some_and(|name| {
            name.len() <= 64
                && name.ends_with(".json")
                && !name.starts_with('.')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        })
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Index {
    pub format: u32,
    /// Higher for each publish (YYYYMMDDNN). Also the built-in data's
    /// (`src/data/data_version.json`).
    pub serial: u64,
    /// The oldest meter that reads these files ("2.1.25"); empty: any.
    #[serde(default)]
    pub min_meter: String,
    /// Each file's path under `src/data` → its hash and size.
    pub files: BTreeMap<String, FileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    /// SHA-256 of the file's text, hex.
    pub sha256: String,
    /// Its size in bytes, unpacked.
    pub size: u64,
}

fn hex_bytes(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect()
}

/// Check the index's signature with `key_hex` and read it: its format, and
/// that every file it names is one an update may carry.
pub fn verify_index(key_hex: &str, body: &[u8], signature_hex: &str) -> Result<Index, String> {
    let key: [u8; 32] = hex_bytes(key_hex).and_then(|k| k.try_into().ok()).ok_or("this build has no game data key")?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| "the game data key is not valid")?;
    let signature: [u8; 64] = hex_bytes(signature_hex)
        .and_then(|s| s.try_into().ok())
        .ok_or("the game data index's signature is malformed")?;
    key.verify_strict(body, &Signature::from_bytes(&signature))
        .map_err(|_| "the game data index's signature does not match: not using it")?;
    let index: Index = serde_json::from_slice(body).map_err(|e| format!("game data index: {e}"))?;
    if index.format != FORMAT {
        return Err(format!("game data index format {} (this meter reads {FORMAT})", index.format));
    }
    let mut total = 0u64;
    for (rel, entry) in &index.files {
        if !updatable(rel) {
            return Err(format!("the game data index names {rel:?}, which an update may not replace"));
        }
        if entry.sha256.len() != 64 || hex_bytes(&entry.sha256).is_none() {
            return Err(format!("the game data index's hash for {rel} is malformed"));
        }
        if entry.size > MAX_FILE {
            return Err(format!("{rel} is larger than {MAX_FILE} bytes"));
        }
        total += entry.size;
    }
    if total > MAX_SET {
        return Err(format!("the game data is larger than {MAX_SET} bytes"));
    }
    Ok(index)
}

/// Whether this meter takes `index`: newer than its built-in data, not older
/// than an index taken before (`seen`), and not made for a newer meter.
pub fn acceptable(index: &Index, bundled_serial: u64, seen: u64, running: &str) -> Result<(), String> {
    if index.serial <= bundled_serial {
        return Err(format!("game data {} is not newer than the built-in {bundled_serial}", index.serial));
    }
    if index.serial < seen {
        return Err(format!("game data {} is older than {seen}, already taken: not using it", index.serial));
    }
    if !index.min_meter.trim().is_empty() && crate::update_check::newer(&index.min_meter, running) {
        return Err(format!("game data {} needs meter {} (this is {running})", index.serial, index.min_meter));
    }
    Ok(())
}

/// Whether `bytes` can stand in for `rel`: UTF-8 JSON, of the shape the
/// meter reads for the files that have a fixed one.
pub fn validate(rel: &str, bytes: &[u8]) -> Result<(), String> {
    let bad = |e: serde_json::Error| format!("{rel}: {e}");
    match rel {
        "dot_skill_ids.json" => serde_json::from_slice::<Vec<i32>>(bytes).map(drop).map_err(bad),
        _ if rel.starts_with("i18n/skills/") || rel.starts_with("i18n/abnormals/") || rel.starts_with("i18n/specialities/") => {
            serde_json::from_slice::<HashMap<String, String>>(bytes).map(drop).map_err(bad)
        }
        _ if rel.starts_with("i18n/npcs/") || rel.starts_with("i18n/dungeons/") => {
            serde_json::from_slice::<HashMap<String, serde_json::Value>>(bytes).map(drop).map_err(bad)
        }
        _ => match serde_json::from_slice::<serde_json::Value>(bytes).map_err(bad)? {
            serde_json::Value::Object(_) | serde_json::Value::Array(_) => Ok(()),
            _ => Err(format!("{rel}: not a table")),
        },
    }
}

/// Where the data comes from: the CDN, or (debug builds, tests) a folder laid
/// out the same way.
pub enum Source {
    Http { client: reqwest::Client, base: String },
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    Folder(PathBuf),
}

impl Source {
    /// `rel` under the source (`index.json`, `files/<hash>.gz`), at most `cap` bytes.
    async fn get(&self, rel: &str, cap: usize) -> Result<Vec<u8>, String> {
        match self {
            Source::Http { client, base } => {
                let url = format!("{base}/{rel}");
                crate::cdn::retry(|| async {
                    let response = client.get(&url).timeout(TIMEOUT).send().await.map_err(|e| format!("{url}: {e}"))?;
                    if !response.status().is_success() {
                        return Err(format!("{url}: {}", response.status()));
                    }
                    crate::update_check::read_capped(response, cap).await.map_err(|e| format!("{url}: {e}"))
                })
                .await
            }
            Source::Folder(dir) => {
                let path = dir.join(rel);
                let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                if bytes.len() > cap {
                    return Err(format!("{}: larger than {cap} bytes", path.display()));
                }
                Ok(bytes)
            }
        }
    }
}

/// `packed` unpacked, if it is gzip of at most `size` bytes.
fn gunzip(packed: &[u8], size: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(packed)
        .take(size + 1)
        .read_to_end(&mut raw)
        .map_err(|e| format!("not gzip: {e}"))?;
    if raw.len() as u64 != size {
        return Err(format!("{} bytes, not {size}", raw.len()));
    }
    Ok(raw)
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Active {
    serial: u64,
    /// The meter that put the set in place; another drops it.
    meter: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Seen {
    serial: u64,
}

/// The game-data folder (`<app data>/game-data`) and what a set is checked
/// against.
pub struct Store {
    pub dir: PathBuf,
    pub key: String,
    pub bundled_serial: u64,
    pub running: String,
}

impl Store {
    fn sets(&self) -> PathBuf {
        self.dir.join("sets")
    }

    fn set_dir(&self, serial: u64) -> PathBuf {
        self.sets().join(serial.to_string())
    }

    fn seen(&self) -> u64 {
        std::fs::read(self.dir.join("seen.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Seen>(&b).ok())
            .map_or(0, |s| s.serial)
    }

    fn write_json(&self, name: &str, value: &impl Serialize) -> Result<(), String> {
        let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
        write_atomic(&self.dir.join(name), &bytes)
    }

    /// The set in place, checked again from scratch; None (and the set
    /// removed) when there is none or it doesn't pass.
    pub fn load(&self) -> Option<Updated> {
        let active: Active = serde_json::from_slice(&std::fs::read(self.dir.join("active.json")).ok()?).ok()?;
        match self.check_set(&active) {
            Ok(updated) => Some(updated),
            Err(why) => {
                tracing::info!("Game data: the downloaded set {} is not used ({why}); using the built-in data", active.serial);
                self.clear();
                None
            }
        }
    }

    fn check_set(&self, active: &Active) -> Result<Updated, String> {
        if active.meter != self.running {
            return Err(format!("put in place by meter {}", active.meter));
        }
        let dir = self.set_dir(active.serial);
        let body = std::fs::read(dir.join("index.json")).map_err(|e| format!("its index: {e}"))?;
        let signature = std::fs::read_to_string(dir.join("index.json.sig")).map_err(|e| format!("its signature: {e}"))?;
        let index = verify_index(&self.key, &body, signature.trim())?;
        if index.serial != active.serial {
            return Err(format!("its index is {}", index.serial));
        }
        acceptable(&index, self.bundled_serial, self.seen(), &self.running)?;
        let mut files = HashMap::new();
        for (rel, entry) in &index.files {
            let path = dir.join("files").join(rel);
            match std::fs::read(&path) {
                Ok(bytes) if sha256_hex(&bytes).eq_ignore_ascii_case(&entry.sha256) => {
                    files.insert(rel.clone(), (path, entry.sha256.clone()));
                }
                Ok(_) => return Err(format!("{rel} differs from its index")),
                // Not kept: it was the same as the built-in copy.
                Err(_) => {}
            }
        }
        Ok(Updated::new(index.serial, files))
    }

    /// Back to the built-in data: the set and its pointer removed (the
    /// serial taken is kept, against an older set served again).
    pub fn clear(&self) {
        let _ = std::fs::remove_file(self.dir.join("active.json"));
        let _ = std::fs::remove_dir_all(self.sets());
    }

    /// Read the index of set `serial` from `source` (0: the newest,
    /// `index.json`) and, when it is one to take and newer than `current`,
    /// download what differs from the built-in data (`bundled`: a file's
    /// built-in bytes) and from `current`, check it and put it in place.
    /// Some(the new set) when one was put in place.
    ///
    /// A set's index is read from its own address (`<serial>/index.json`),
    /// which never changes once published: a CDN still holding an older
    /// `index.json` can't hand it out for the serial the manifest names.
    pub async fn update(
        &self,
        source: &Source,
        serial: u64,
        bundled: &(dyn Fn(&str) -> Option<Vec<u8>> + Sync),
        current: Option<&Updated>,
    ) -> Result<Option<Updated>, String> {
        let at = if serial > 0 { format!("{serial}/index.json") } else { "index.json".to_string() };
        let (body, signature) = (source.get(&at, MAX_INDEX).await?, source.get(&format!("{at}.sig"), MAX_SIGNATURE).await?);
        let signature = String::from_utf8_lossy(&signature).trim().to_string();
        let index = verify_index(&self.key, &body, &signature)?;
        if serial > 0 && index.serial != serial {
            return Err(format!("{at} is set {}", index.serial));
        }
        acceptable(&index, self.bundled_serial, self.seen(), &self.running)?;
        if current.is_some_and(|c| c.serial == index.serial) {
            return Ok(None);
        }

        // Each file: the built-in copy's (nothing to keep), the current
        // set's (copied over), or downloaded.
        let mut keep: Vec<(String, Vec<u8>)> = Vec::new();
        let mut downloaded = 0usize;
        for (rel, entry) in &index.files {
            if bundled(rel).is_some_and(|b| sha256_hex(&b).eq_ignore_ascii_case(&entry.sha256)) {
                continue;
            }
            let reuse = current.and_then(|c| c.read(rel)).filter(|b| sha256_hex(b).eq_ignore_ascii_case(&entry.sha256));
            let bytes = match reuse {
                Some(bytes) => bytes,
                None => {
                    let cap = (entry.size + 64 * 1024) as usize;
                    let packed = source.get(&format!("files/{}.gz", entry.sha256.to_ascii_lowercase()), cap).await?;
                    let bytes = gunzip(&packed, entry.size).map_err(|e| format!("{rel}: {e}"))?;
                    if !sha256_hex(&bytes).eq_ignore_ascii_case(&entry.sha256) {
                        return Err(format!("{rel} does not match the game data index: not using it"));
                    }
                    downloaded += 1;
                    bytes
                }
            };
            validate(rel, &bytes)?;
            keep.push((rel.clone(), bytes));
        }

        // Staged, then renamed into place and named in active.json.
        std::fs::create_dir_all(self.sets()).map_err(|e| e.to_string())?;
        let target = self.set_dir(index.serial);
        let staging = self.sets().join(format!("{}.staging", index.serial));
        let _ = std::fs::remove_dir_all(&staging);
        let staged = (|| -> std::io::Result<()> {
            for (rel, bytes) in &keep {
                let file = staging.join("files").join(rel);
                std::fs::create_dir_all(file.parent().unwrap_or(&staging))?;
                std::fs::write(&file, bytes)?;
            }
            std::fs::create_dir_all(&staging)?;
            std::fs::write(staging.join("index.json"), &body)?;
            std::fs::write(staging.join("index.json.sig"), format!("{signature}\n"))?;
            let _ = std::fs::remove_dir_all(&target);
            std::fs::rename(&staging, &target)
        })();
        if let Err(e) = staged {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(format!("game data not saved: {e}"));
        }
        self.write_json("active.json", &Active { serial: index.serial, meter: self.running.clone() })?;
        if index.serial > self.seen() {
            self.write_json("seen.json", &Seen { serial: index.serial })?;
        }
        // The sets before it.
        if let Ok(entries) = std::fs::read_dir(self.sets()) {
            for entry in entries.flatten() {
                if entry.path() != target {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
        tracing::info!(
            "Game data: set {} in place ({} files differ from the built-in data, {downloaded} downloaded)",
            index.serial,
            keep.len()
        );
        // As the next start will read it.
        self.check_set(&Active { serial: index.serial, meter: self.running.clone() }).map(Some)
    }
}

/// Replace `path` whole, or not at all.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    crate::atomic_file::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

// ---- the meter's side ------------------------------------------------------

/// Where the index lives and the key that signs it. A debug build takes them
/// from `A2_GAME_DATA_URL` (a base URL, or a folder laid out as the CDN) and
/// `A2_GAME_DATA_KEY` (hex) when set, to try a publish against a local copy
/// with a key of its own; a release build never does.
fn source(client: &reqwest::Client) -> Source {
    #[cfg(debug_assertions)]
    if let Ok(url) = std::env::var("A2_GAME_DATA_URL") {
        let url = url.trim().trim_end_matches('/').to_string();
        return if url.starts_with("http://") || url.starts_with("https://") {
            Source::Http { client: client.clone(), base: url }
        } else {
            Source::Folder(PathBuf::from(url))
        };
    }
    Source::Http { client: client.clone(), base: BASE_URL.to_string() }
}

fn public_key() -> String {
    #[cfg(debug_assertions)]
    if let Ok(key) = std::env::var("A2_GAME_DATA_KEY") {
        return key.trim().to_string();
    }
    crate::update_check::UPDATE_PUBLIC_KEY_HEX.to_string()
}

/// Whether a debug build reads the data from elsewhere: then it checks at
/// start and on every update check, whatever the manifest says.
pub fn overridden() -> bool {
    cfg!(debug_assertions) && std::env::var_os("A2_GAME_DATA_URL").is_some()
}

pub fn store(app_data_dir: &Path) -> Store {
    Store {
        dir: app_data_dir.join("game-data"),
        key: public_key(),
        bundled_serial: data_files::bundled_serial(),
        running: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// At start, before any data file is read: the downloaded set, if it still
/// checks out.
pub fn load_at_start(app_data_dir: &Path) {
    match store(app_data_dir).load() {
        Some(updated) => {
            tracing::info!(
                "Game data: downloaded set {} ({} files; built in: {})",
                updated.serial,
                updated.paths().count(),
                data_files::bundled_serial()
            );
            data_files::set_updated(Some(Arc::new(updated)));
        }
        None => tracing::info!("Game data: built in ({})", data_files::bundled_serial()),
    }
}

/// The newest data serial this meter has: its download's, else its own.
pub fn current_serial() -> u64 {
    data_files::updated().map_or(0, |u| u.serial).max(data_files::bundled_serial())
}

static CHECKING: AtomicBool = AtomicBool::new(false);

/// After the update check read the manifest: when it names newer data than
/// this meter has (`hint`, its `dataSerial`), download it and put it in
/// place. `applied` is called with the new set once it is in place, to
/// reload what reads it. One check at a time; failures are logged and leave
/// the data as it was.
pub async fn check(
    client: &reqwest::Client,
    app_data_dir: &Path,
    data_dir: Option<PathBuf>,
    hint: u64,
    applied: impl FnOnce(u64) + Send,
) {
    if !overridden() && hint <= current_serial() {
        return;
    }
    if CHECKING.swap(true, Ordering::AcqRel) {
        return;
    }
    // Free again however the check ends, a dropped one too.
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            CHECKING.store(false, Ordering::Release);
        }
    }
    let _done = Done;
    let store = store(app_data_dir);
    let source = source(client);
    let bundled = move |rel: &str| data_files::read_bundled_bytes(data_dir.as_deref(), rel);
    let current = data_files::updated();
    let result = store.update(&source, if overridden() { 0 } else { hint }, &bundled, current.as_deref()).await;
    match result {
        Ok(Some(updated)) => {
            let serial = updated.serial;
            data_files::set_updated(Some(Arc::new(updated)));
            applied(serial);
        }
        Ok(None) => {}
        Err(e) => tracing::info!("Game data: no update taken: {e}"),
    }
}

/// The app's built-in pages, with a game-data update's files served in place
/// of their built-in copies (`/i18n/npcs/en.json`, `/data/abnormals.json`),
/// so every page reads the same data the meter does. Anything else, and any
/// file the update has no good copy of, as built.
pub struct UpdatedAssets<R: tauri::Runtime>(Arc<Box<dyn tauri::Assets<R>>>);

impl<R: tauri::Runtime> UpdatedAssets<R> {
    /// Over `built`, the pages as built. Those stay what
    /// `data_files::read_bundled_bytes` reads (`set_embedded`): what a new set
    /// is compared with must be the built-in copy, never the set in place.
    pub fn over(built: Box<dyn tauri::Assets<R>>) -> Self {
        let built = Arc::new(built);
        let reader = Arc::clone(&built);
        data_files::set_embedded(move |path| {
            reader.get(&tauri::utils::assets::AssetKey::from(path)).map(std::borrow::Cow::into_owned)
        });
        Self(built)
    }
}

/// The data file a page's path is (`/data/x.json` is `src/data/x.json`).
fn data_path(key: &str) -> Option<&str> {
    let key = key.trim_start_matches('/');
    if key.starts_with("i18n/") {
        Some(key)
    } else {
        key.strip_prefix("data/")
    }
}

impl<R: tauri::Runtime> tauri::Assets<R> for UpdatedAssets<R> {
    fn setup(&self, app: &tauri::App<R>) {
        self.0.setup(app);
    }

    fn get(&self, key: &tauri::utils::assets::AssetKey) -> Option<std::borrow::Cow<'_, [u8]>> {
        if let Some(bytes) = data_path(key.as_ref()).filter(|rel| updatable(rel)).and_then(data_files::read_updated) {
            return Some(std::borrow::Cow::Owned(bytes));
        }
        self.0.get(key)
    }

    fn iter(&self) -> Box<tauri::utils::assets::AssetsIter<'_>> {
        self.0.iter()
    }

    fn csp_hashes(
        &self,
        html_path: &tauri::utils::assets::AssetKey,
    ) -> Box<dyn Iterator<Item = tauri::utils::assets::CspHash<'_>> + '_> {
        self.0.csp_hashes(html_path)
    }
}

/// Stands in for the pages for the moment `UpdatedAssets` takes them over.
pub struct NoAssets;

impl<R: tauri::Runtime> tauri::Assets<R> for NoAssets {
    fn get(&self, _: &tauri::utils::assets::AssetKey) -> Option<std::borrow::Cow<'_, [u8]>> {
        None
    }

    fn iter(&self) -> Box<tauri::utils::assets::AssetsIter<'_>> {
        Box::new(std::iter::empty())
    }

    fn csp_hashes(&self, _: &tauri::utils::assets::AssetKey) -> Box<dyn Iterator<Item = tauri::utils::assets::CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    /// A throwaway key, never a real one.
    fn test_key() -> (SigningKey, String) {
        let key = SigningKey::from_bytes(&[42u8; 32]);
        let public = key.verifying_key().to_bytes().iter().map(|b| format!("{b:02x}")).collect();
        (key, public)
    }

    fn sign(key: &SigningKey, body: &[u8]) -> String {
        key.sign(body).to_bytes().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(bytes).unwrap();
        gz.finish().unwrap()
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2-game-data-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A CDN folder: `files` published as set `serial`, signed with `key`.
    fn publish(cdn: &Path, key: &SigningKey, serial: u64, min_meter: &str, files: &[(&str, &[u8])]) {
        let mut entries = BTreeMap::new();
        std::fs::create_dir_all(cdn.join("files")).unwrap();
        for (rel, bytes) in files {
            let hash = sha256_hex(bytes);
            std::fs::write(cdn.join("files").join(format!("{hash}.gz")), gzip(bytes)).unwrap();
            entries.insert(rel.to_string(), FileEntry { sha256: hash, size: bytes.len() as u64 });
        }
        let index = Index { format: 1, serial, min_meter: min_meter.into(), files: entries };
        let body = serde_json::to_vec_pretty(&index).unwrap();
        // The newest at index.json, and each set at its own address.
        let own = cdn.join(serial.to_string());
        std::fs::create_dir_all(&own).unwrap();
        for at in [cdn.to_path_buf(), own] {
            std::fs::write(at.join("index.json.sig"), sign(key, &body)).unwrap();
            std::fs::write(at.join("index.json"), &body).unwrap();
        }
    }

    fn store_in(dir: &Path, key: &str) -> Store {
        Store { dir: dir.join("game-data"), key: key.into(), bundled_serial: 100, running: "2.1.25".into() }
    }

    /// The built-in data the tests compare against.
    fn bundled(rel: &str) -> Option<Vec<u8>> {
        match rel {
            "dot_skill_ids.json" => Some(b"[1,2,3]".to_vec()),
            "i18n/skills/en.json" => Some(br#"{"10000":"Basic Attack"}"#.to_vec()),
            _ => None,
        }
    }

    const NEW_SKILLS: &[u8] = br#"{"10000":"Basic Attack","10001":"New Skill"}"#;
    const NEW_NPCS: &[u8] = br#"{"2000002":{"name":"New Boss","isBoss":true}}"#;

    #[test]
    fn a_good_signature_reads_and_a_bad_one_is_refused() {
        let (key, public) = test_key();
        let body = br#"{"format":1,"serial":200,"files":{"dot_skill_ids.json":{"sha256":"0000000000000000000000000000000000000000000000000000000000000000","size":3}}}"#;
        let sig = sign(&key, body);
        assert_eq!(verify_index(&public, body, &sig).unwrap().serial, 200);
        let tampered = String::from_utf8_lossy(body).replace("200", "201");
        assert!(verify_index(&public, tampered.as_bytes(), &sig).is_err(), "changed after signing");
        assert!(verify_index(crate::update_check::UPDATE_PUBLIC_KEY_HEX, body, &sig).is_err(), "another key");
        assert!(verify_index(&public, body, "abcd").is_err(), "malformed");
        assert!(verify_index("", body, &sig).is_err(), "no key");
    }

    #[test]
    fn an_index_may_name_only_game_data() {
        let (key, public) = test_key();
        for rel in ["i18n/ui/en.json", "../x.json", "i18n/npcs/../ui/en.json", "index.html", "i18n/npcs/sub/en.json"] {
            let body = format!(
                r#"{{"format":1,"serial":200,"files":{{"{rel}":{{"sha256":"{}","size":1}}}}}}"#,
                "0".repeat(64)
            );
            assert!(verify_index(&public, body.as_bytes(), &sign(&key, body.as_bytes())).is_err(), "{rel}");
        }
        assert!(updatable("i18n/npcs/zh-Hant.json"));
        assert!(updatable("dungeon_bosses.json"));
        assert!(!updatable("data_version.json"));
        let other_format = br#"{"format":2,"serial":200,"files":{}}"#;
        assert!(verify_index(&public, other_format, &sign(&key, other_format)).is_err());
    }

    #[test]
    fn older_or_unreadable_data_is_not_taken() {
        let index = |serial: u64, min: &str| Index { format: 1, serial, min_meter: min.into(), files: BTreeMap::new() };
        assert!(acceptable(&index(200, ""), 100, 0, "2.1.25").is_ok());
        assert!(acceptable(&index(100, ""), 100, 0, "2.1.25").is_err(), "the built-in data's own serial");
        assert!(acceptable(&index(99, ""), 100, 0, "2.1.25").is_err(), "older than the built-in data");
        assert!(acceptable(&index(200, ""), 100, 300, "2.1.25").is_err(), "older than one already taken");
        assert!(acceptable(&index(300, ""), 100, 300, "2.1.25").is_ok(), "the one already taken");
        assert!(acceptable(&index(200, "2.1.25"), 100, 0, "2.1.25").is_ok());
        assert!(acceptable(&index(200, "2.1.26"), 100, 0, "2.1.25").is_err(), "for a newer meter");
    }

    #[test]
    fn files_must_have_their_shape() {
        assert!(validate("dot_skill_ids.json", b"[1,2]").is_ok());
        assert!(validate("dot_skill_ids.json", br#"{"a":1}"#).is_err());
        assert!(validate("i18n/skills/en.json", br#"{"1":"A"}"#).is_ok());
        assert!(validate("i18n/skills/en.json", br#"{"1":{"name":"A"}}"#).is_err());
        assert!(validate("i18n/npcs/en.json", br#"{"1":{"name":"A"}}"#).is_ok());
        assert!(validate("servers.json", b"\"text\"").is_err());
        assert!(validate("servers.json", b"{").is_err());
    }

    /// Published to a folder with a throwaway key, downloaded, put in place
    /// and read back as the next start reads it; only what differs from the
    /// built-in data is kept.
    #[tokio::test(flavor = "current_thread")]
    async fn a_published_set_is_downloaded_and_read_at_the_next_start() {
        let dir = temp("e2e");
        let cdn = dir.join("cdn");
        let (key, public) = test_key();
        publish(&cdn, &key, 200, "2.1.25", &[
            ("dot_skill_ids.json", b"[1,2,3]"),
            ("i18n/skills/en.json", NEW_SKILLS),
            ("i18n/npcs/en.json", NEW_NPCS),
        ]);
        let store = store_in(&dir, &public);
        let source = Source::Folder(cdn.clone());
        // The serial the manifest names, read from its own address.
        let updated = store.update(&source, 200, &bundled, None).await.unwrap().expect("a new set");
        assert_eq!(updated.serial, 200);
        let mut paths: Vec<_> = updated.paths().collect();
        paths.sort();
        assert_eq!(paths, ["i18n/npcs/en.json", "i18n/skills/en.json"], "the DoT list is the built-in one");
        assert_eq!(updated.read("i18n/skills/en.json").as_deref(), Some(NEW_SKILLS));

        // The next start.
        let loaded = store.load().expect("checks out");
        assert_eq!(loaded.serial, 200);
        assert_eq!(loaded.read("i18n/npcs/en.json").as_deref(), Some(NEW_NPCS));
        // Read through data_files, as the meter does.
        let lookup = crate::i18n::lookup::NpcLookup::new();
        lookup.load_from_json(&String::from_utf8(loaded.read("i18n/npcs/en.json").unwrap()).unwrap());
        assert!(lookup.is_boss(2000002));

        // The same index again: nothing to do.
        assert!(store.update(&source, 0, &bundled, Some(&loaded)).await.unwrap().is_none());

        // A newer one with one more change: the unchanged file is copied over,
        // not downloaded (its packed copy is gone from the CDN).
        let skills_gz = cdn.join("files").join(format!("{}.gz", sha256_hex(NEW_SKILLS)));
        publish(&cdn, &key, 201, "", &[("i18n/skills/en.json", NEW_SKILLS), ("dot_skill_ids.json", b"[1,2,3,4]")]);
        std::fs::remove_file(&skills_gz).unwrap();
        let newer = store.update(&source, 201, &bundled, Some(&loaded)).await.unwrap().expect("set 201");
        assert_eq!(newer.serial, 201);
        assert_eq!(newer.read("dot_skill_ids.json").as_deref(), Some(&b"[1,2,3,4]"[..]));
        assert!(!newer.has("i18n/npcs/en.json"), "dropped from the index: the built-in copy again");
        assert!(!store.set_dir(200).exists(), "the older set is removed");
        assert_eq!(store.load().unwrap().serial, 201);
        // A set's address holds that set: one copied there under another
        // serial is refused.
        std::fs::copy(cdn.join("200/index.json"), cdn.join("201/index.json")).unwrap();
        std::fs::copy(cdn.join("200/index.json.sig"), cdn.join("201/index.json.sig")).unwrap();
        let fresh = Store { dir: dir.join("fresh"), ..store_in(&dir, &public) };
        assert!(fresh.update(&source, 201, &bundled, None).await.unwrap_err().contains("is set 200"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_rollback_is_refused() {
        let dir = temp("rollback");
        let (key, public) = test_key();
        let store = store_in(&dir, &public);
        let new = dir.join("new");
        let old = dir.join("old");
        publish(&new, &key, 300, "", &[("i18n/skills/en.json", NEW_SKILLS)]);
        publish(&old, &key, 200, "", &[("i18n/skills/en.json", br#"{"1":"Old"}"#)]);
        let taken = store.update(&Source::Folder(new), 0, &bundled, None).await.unwrap().unwrap();
        let refused = store.update(&Source::Folder(old.clone()), 0, &bundled, Some(&taken)).await;
        assert!(refused.unwrap_err().contains("older"), "an older signed index served again");
        assert_eq!(store.load().unwrap().serial, 300, "the newer set stays");
        // Even with the set gone (cleared, or a new meter), never back past 300.
        store.clear();
        assert!(store.update(&Source::Folder(old), 0, &bundled, None).await.is_err());
        // And never older than the built-in data.
        let below = dir.join("below");
        publish(&below, &key, 50, "", &[("i18n/skills/en.json", NEW_SKILLS)]);
        let fresh = Store { dir: dir.join("fresh"), ..store_in(&dir, &public) };
        assert!(fresh.update(&Source::Folder(below), 0, &bundled, None).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file that doesn't match the index is never put in place, and a set
    /// changed on disk afterwards is dropped at the next start: the built-in
    /// data is read.
    #[tokio::test(flavor = "current_thread")]
    async fn a_hash_mismatch_falls_back_to_the_built_in_data() {
        let dir = temp("mismatch");
        let cdn = dir.join("cdn");
        let (key, public) = test_key();
        publish(&cdn, &key, 200, "", &[("i18n/skills/en.json", NEW_SKILLS), ("i18n/npcs/en.json", NEW_NPCS)]);
        // The CDN serves something else under the skills file's name.
        let skills_gz = cdn.join("files").join(format!("{}.gz", sha256_hex(NEW_SKILLS)));
        std::fs::write(&skills_gz, gzip(br#"{"10000":"Evil"}"#)).unwrap();
        let store = store_in(&dir, &public);
        let source = Source::Folder(cdn.clone());
        assert!(store.update(&source, 0, &bundled, None).await.is_err());
        assert!(store.load().is_none(), "nothing put in place");
        assert!(!store.sets().exists() || std::fs::read_dir(store.sets()).unwrap().next().is_none(), "no half set");

        // Served right, then changed on disk.
        std::fs::write(&skills_gz, gzip(NEW_SKILLS)).unwrap();
        let updated = store.update(&source, 0, &bundled, None).await.unwrap().unwrap();
        let kept = store.set_dir(200).join("files/i18n/skills/en.json");
        std::fs::write(&kept, br#"{"10000":"Changed"}"#).unwrap();
        assert!(updated.read("i18n/skills/en.json").is_none(), "a read checks the hash again");
        assert!(store.load().is_none(), "the next start drops the set");
        assert!(!store.dir.join("active.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_bad_signature_changes_nothing() {
        let dir = temp("badsig");
        let cdn = dir.join("cdn");
        let (key, public) = test_key();
        publish(&cdn, &key, 200, "", &[("i18n/skills/en.json", NEW_SKILLS)]);
        let other = SigningKey::from_bytes(&[43u8; 32]);
        let body = std::fs::read(cdn.join("index.json")).unwrap();
        std::fs::write(cdn.join("index.json.sig"), sign(&other, &body)).unwrap();
        let store = store_in(&dir, &public);
        assert!(store.update(&Source::Folder(cdn), 0, &bundled, None).await.unwrap_err().contains("signature"));
        assert!(store.load().is_none());

        // A set on disk whose index no longer verifies is dropped at start.
        let good = dir.join("good");
        publish(&good, &key, 201, "", &[("i18n/skills/en.json", NEW_SKILLS)]);
        store.update(&Source::Folder(good), 0, &bundled, None).await.unwrap().unwrap();
        std::fs::write(store.set_dir(201).join("index.json.sig"), sign(&other, b"x")).unwrap();
        assert!(store.load().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn another_meter_version_drops_the_set() {
        let dir = temp("version");
        let cdn = dir.join("cdn");
        let (key, public) = test_key();
        publish(&cdn, &key, 200, "", &[("i18n/skills/en.json", NEW_SKILLS)]);
        let store = store_in(&dir, &public);
        store.update(&Source::Folder(cdn.clone()), 0, &bundled, None).await.unwrap().unwrap();
        let upgraded = Store { running: "2.1.26".into(), ..store_in(&dir, &public) };
        assert!(upgraded.load().is_none(), "a new meter brings its own data");
        // It downloads the set again against its own built-in data.
        assert_eq!(upgraded.update(&Source::Folder(cdn), 0, &bundled, None).await.unwrap().unwrap().serial, 200);
        assert_eq!(upgraded.load().unwrap().serial, 200);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pages_paths_map_to_data_files() {
        assert_eq!(data_path("/i18n/npcs/en.json"), Some("i18n/npcs/en.json"));
        assert_eq!(data_path("/data/abnormals.json"), Some("abnormals.json"));
        assert_eq!(data_path("/index.html"), None);
    }

    /// The publish tool takes the files an update may carry, and no others.
    #[test]
    fn the_publish_tool_lists_the_same_files() {
        let tool = include_str!("../../tools/publish-game-data.mjs");
        let list = |name: &str| -> Vec<String> {
            let start = tool.find(&format!("export const {name} = [")).expect(name);
            let body = &tool[start..start + tool[start..].find("];").unwrap()];
            body.split('"').skip(1).step_by(2).map(str::to_string).collect()
        };
        assert_eq!(list("UPDATABLE_FILES"), UPDATABLE_FILES);
        assert_eq!(list("UPDATABLE_DIRS"), UPDATABLE_DIRS);
    }

    /// A file an update may carry that 2.1.25 to 2.1.30 do not take is left
    /// out of sets for them (the tool's FILE_SINCE): those meters refuse a
    /// whole set that names it (boss_skills.json, sets 2026122600 and -01).
    #[test]
    fn a_file_older_meters_refuse_has_a_first_meter() {
        const SINCE_2_1_25: &[&str] = &[
            "abnormals.json", "dot_skill_ids.json", "dungeon_bosses.json", "open_world_maps.json",
            "player_summon_npcs.json", "resource_restore_skills.json", "servers.json", "skill_icons.json",
            "stat_names.json",
        ];
        let tool = include_str!("../../tools/publish-game-data.mjs");
        let start = tool.find("export const FILE_SINCE = {").expect("FILE_SINCE");
        let body = &tool[start..start + tool[start..].find("};").unwrap()];
        let since: Vec<&str> = body.split('"').skip(1).step_by(4).collect();
        for file in UPDATABLE_FILES {
            assert!(
                SINCE_2_1_25.contains(file) || since.contains(file),
                "{file}: meters 2.1.25 to 2.1.30 refuse a set naming it; give it a FILE_SINCE in the publish tool"
            );
        }
        assert!(since.iter().all(|f| UPDATABLE_FILES.contains(f)), "{since:?}");
    }

    /// What `tools/publish-game-data.mjs` wrote, taken as a meter takes it:
    ///
    ///   node tools/publish-game-data.mjs --key <throwaway seed file> --out <dir>
    ///   A2_GAME_DATA_E2E=<dir> A2_GAME_DATA_KEY=<its public half> \
    ///     cargo test --lib game_data::tests::a_publish_from_the_tool -- --ignored
    ///
    /// The built-in NPC table is made to differ, so that file is downloaded,
    /// unpacked and checked; the others match the source tree and are not.
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a publish made with a throwaway key (see above)"]
    async fn a_publish_from_the_tool_is_taken() {
        let out = PathBuf::from(std::env::var("A2_GAME_DATA_E2E").expect("A2_GAME_DATA_E2E"));
        let key = std::env::var("A2_GAME_DATA_KEY").expect("A2_GAME_DATA_KEY");
        let index: Index = serde_json::from_slice(&std::fs::read(out.join("data/index.json")).unwrap()).unwrap();
        let source = Source::Folder(out.join("data"));
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/data");
        let bundled = move |rel: &str| {
            if rel == "i18n/npcs/en.json" {
                return Some(b"{}".to_vec());
            }
            std::fs::read(src.join(rel)).ok()
        };
        let dir = temp("tool");
        let store = Store { dir: dir.join("game-data"), key, bundled_serial: data_files::bundled_serial(), running: "2.1.25".into() };
        let updated = store.update(&source, index.serial, &bundled, None).await.unwrap().expect("taken");
        assert_eq!(updated.paths().collect::<Vec<_>>(), ["i18n/npcs/en.json"]);
        let npcs = String::from_utf8(store.load().unwrap().read("i18n/npcs/en.json").unwrap()).unwrap();
        let lookup = crate::i18n::lookup::NpcLookup::new();
        lookup.load_from_json(&npcs);
        assert!(lookup.is_boss(2301208), "Terminator Bargott, from the downloaded table");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
