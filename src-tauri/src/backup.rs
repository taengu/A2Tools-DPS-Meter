//! Supporter backups to a2tools.app: everything the meter keeps that can't be
//! rebuilt (settings, personal bests, character sheets, the entry ledger, the
//! fight history, every plugin's data, and the upload slices when asked), so a
//! lost or new PC loses nothing. A supporter perk: the site checks it.
//!
//! The site stores each file once by its SHA-256 (over the file's own bytes)
//! and a snapshot lists path → hash, so a backup sends only what changed:
//!
//! 1. `GET /api/backup`: mode (active / read_only / none), quota, snapshots.
//! 2. `POST /api/backup/missing` with every file's path, hash and size: the
//!    hashes the site lacks.
//! 3. `PUT /api/backup/blob/{sha256}` for each, three at a time: JSON gzipped
//!    (`Content-Encoding: gzip`), slices (already .gz) as they are.
//! 4. `POST /api/backup/snapshots` with the whole list.
//!
//! A restore downloads a snapshot into `restore-pending/`, checks every hash,
//! and the meter restarts: at the next start, before anything is read,
//! `apply_pending` moves each file into place, keeping the one it replaces in
//! `restore-previous/`. Files the snapshot doesn't hold are left as they are.
//!
//! Never sent: packet captures, debug logs, the account token, caches
//! (icons, the history index, plugin code), `.bak` leftovers. `settings.json`
//! goes without its secrets (the OBS overlay key: `is_secret_key`), and a
//! restore keeps this PC's.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::account::{base_url, secret};

/// "true": automatic backups. Off until the supporter chooses: the meter
/// asks once (core.js `maybeShowBackupPrompt`), and "false" is a no.
pub const AUTO_KEY: &str = "dpsMeter.backupAuto";
/// "true" sends the upload slices too (off by default: large, and only
/// needed to upload or verify a fight).
pub const SLICES_KEY: &str = "dpsMeter.backupSlices";

/// Automatic backups at most this often (after a fight is saved, at start).
const AUTO_EVERY_MS: i64 = 60 * 60 * 1000;
/// The site's largest file, unless it says otherwise (16 MB).
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_FILES: usize = 5000;
const UPLOADS_AT_ONCE: usize = 3;
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

const PENDING_DIR: &str = "restore-pending";
const PREVIOUS_DIR: &str = "restore-previous";
/// Written last into `restore-pending/`: only a complete download is applied.
const READY_FILE: &str = ".ready";
/// When the last automatic attempt and the last backup were (not backed up).
const STATE_FILE: &str = "backup_state.json";

const ROOT_FILES: [&str; 4] = ["settings.json", "personal_bests.json", "character_sheets.json", "entry_ledger.json"];

static RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    last_attempt_ms: i64,
    #[serde(default)]
    last_backup_ms: i64,
    #[serde(default)]
    last_files: usize,
    #[serde(default)]
    last_error: Option<String>,
}

fn load_state(dir: &Path) -> State {
    std::fs::read(dir.join(STATE_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_state(dir: &Path, state: &State) {
    if let Ok(json) = serde_json::to_vec(state) {
        let _ = crate::atomic_file::write(&dir.join(STATE_FILE), &json);
    }
}

// ── Which files ────────────────────────────────────────────────────────────

/// The site's rule for a path, kept the same here so the meter never sends
/// one it refuses: relative, "/" between at most 5 parts of
/// `[A-Za-z0-9._-]{1,96}` (no "." or ".."), ending .json/.jsonl/.gz/.csv/.txt,
/// and not a credential, capture, debug log, `.bak` leftover or icon cache.
pub fn allowed(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.is_empty() || parts.len() > 5 {
        return false;
    }
    let part_ok = |p: &&str| {
        !p.is_empty()
            && p.len() <= 96
            && *p != "."
            && *p != ".."
            && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    if !parts.iter().all(part_ok) || parts[0] == "icon_cache" {
        return false;
    }
    let name = parts[parts.len() - 1].to_ascii_lowercase();
    if !["json", "jsonl", "gz", "csv", "txt"].iter().any(|e| name.ends_with(&format!(".{e}"))) {
        return false;
    }
    !(["credentials", "token", "secret", "password"].iter().any(|w| name.contains(w))
        || name.starts_with("packets_")
        || name.starts_with("debug")
        || name.contains(".bak"))
}

/// A settings key that holds a secret: never sent, and kept from this PC on
/// a restore. The site refuses a settings.json with one, at any depth.
pub fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    ["overlaykey", "token", "secret", "password"].iter().any(|w| k.contains(w))
}

/// Settings that belong to this PC and change what the meter trusts or
/// shares: never sent, and never taken from a backup (this PC's value stays,
/// or none). A backup's developer-mode folders would load unreviewed plugin
/// code, from a network path too; the others turn on administrator rights,
/// uploads, party presence, the OBS server or a capture device (2.1.10
/// pre-release security check, B2). The screenshot folders are this PC's
/// too: a backup's could point screenshots at a network share, which hands
/// it the Windows login's hash (2.1.31 pre-release security check).
const PC_ONLY_KEYS: [&str; 12] = [
    "dpsMeter.pluginDevMode",
    "dpsMeter.devPlugins",
    "dpsMeter.runAsAdmin",
    "dpsMeter.guestUpload",
    "dpsMeter.autoUpload",
    "dpsMeter.partyPresence",
    "dpsMeter.manualDevice",
    "dpsMeter.streamOverlay",
    "dpsMeter.streamOverlayPort",
    "dpsMeter.streamOverlayName",
    "dpsMeter.screenshotFolderPicked",
    "dpsMeter.detailsScreenshotFolder",
];

fn kept_from_this_pc(key: &str) -> bool {
    is_secret_key(key) || PC_ONLY_KEYS.contains(&key)
}

/// Whether a restore may write `path`: exactly what `paths` backs up (the
/// root files, fights, plugin data, slices), each part a plain name, and
/// nothing else in the data folder (plugin code and its proofs above all:
/// a site could otherwise write any .json there, security check B1).
fn restorable(path: &str) -> bool {
    if !allowed(path) {
        return false;
    }
    let plain = |n: &str| crate::history::fight_history::is_plain_name(n);
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        [name] => ROOT_FILES.contains(name),
        ["history", name] => plain(name) && name.ends_with(".json"),
        ["plugin-data", plugin, name] => plain(plugin) && plain(name) && name.ends_with(".json"),
        ["slices", name] => plain(name) && (name.ends_with(".a2es.gz") || name.ends_with(".json")),
        _ => false,
    }
}

fn strip_secrets(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.retain(|k, _| !is_secret_key(k));
            map.values_mut().for_each(strip_secrets);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(strip_secrets),
        _ => {}
    }
}

/// The paths a backup holds, relative with "/".
fn paths(dir: &Path, slices: bool) -> Vec<String> {
    let mut out: Vec<String> = ROOT_FILES.iter().filter(|f| dir.join(f).is_file()).map(|f| f.to_string()).collect();
    let files_in = |sub: &str, keep: &dyn Fn(&str) -> bool| -> Vec<String> {
        std::fs::read_dir(dir.join(sub))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter(|n| keep(n))
            .map(|n| format!("{sub}/{n}"))
            .collect()
    };
    out.extend(files_in("history", &|n| n.ends_with(".json")));
    for plugin in std::fs::read_dir(dir.join("plugin-data")).into_iter().flatten().flatten() {
        if !plugin.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Some(name) = plugin.file_name().to_str().map(str::to_string) else { continue };
        out.extend(files_in(&format!("plugin-data/{name}"), &|n| n.ends_with(".json")));
    }
    if slices {
        out.extend(files_in("slices", &|n| n.ends_with(".a2es.gz") || n.ends_with(".json")));
    }
    out.retain(|p| allowed(p));
    out.sort();
    out
}

/// A file's bytes as the backup holds them: settings.json without secrets.
fn content(dir: &Path, path: &str) -> Option<Vec<u8>> {
    let bytes = std::fs::read(dir.join(path)).ok()?;
    if path != "settings.json" {
        return Some(bytes);
    }
    let mut value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    strip_secrets(&mut value);
    if let Some(map) = value.as_object_mut() {
        map.retain(|k, _| !PC_ONLY_KEYS.contains(&k.as_str()));
    }
    serde_json::to_vec(&value).ok()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let _ = enc.write_all(bytes);
    enc.finish().unwrap_or_default()
}

/// At most `cap` bytes once unzipped: more is refused (a gzip bomb).
fn gunzip(bytes: &[u8], cap: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes).take(cap + 1).read_to_end(&mut out).ok()?;
    (out.len() as u64 <= cap).then_some(out)
}

/// The largest file a restore takes once unzipped: a fight's JSON runs to a
/// few MB, a plugin's data to 1 MB.
const MAX_UNZIPPED: u64 = 64 * 1024 * 1024;

// ── The site ───────────────────────────────────────────────────────────────

fn token(dir: &Path) -> Result<String, String> {
    match secret::load_stored(dir) {
        secret::Stored::Token(t) => Ok(t),
        secret::Stored::Missing => Err("Sign in to your A2 Tools account first.".into()),
        secret::Stored::Locked => Err("The desktop keyring is locked: unlock it and try again.".into()),
    }
}

/// The site's error in words a player understands.
async fn body_json(response: reqwest::Response) -> Option<serde_json::Value> {
    response.text().await.ok().and_then(|t| serde_json::from_str(&t).ok())
}

async fn site_error(response: reqwest::Response) -> String {
    let status = response.status().as_u16();
    let body = body_json(response).await.unwrap_or_default();
    let code = body["error"].as_str().unwrap_or("");
    match (status, code) {
        (401, _) => "Your sign-in has expired: sign in again in Settings.".into(),
        (403, "read_only") => {
            "Your supporter status has ended: the backup can still be restored, but no new ones are made.".into()
        }
        (403, _) => "Backups are a supporter perk.".into(),
        (413, "over_quota") => {
            let mb = |v: &serde_json::Value| v.as_u64().map_or(0, |b| b / (1024 * 1024));
            format!("Backup storage is full ({} of {} MB).", mb(&body["used_bytes"]), mb(&body["quota_bytes"]))
        }
        (413, _) => "A file is too large to back up.".into(),
        (429, _) => "Too many backups for now: try again in a while.".into(),
        _ => format!(
            "a2tools.app could not do it ({status}{}).",
            body["message"].as_str().map(|m| format!(": {m}")).unwrap_or_default()
        ),
    }
}

/// "Could not reach a2tools.app.", with why logged: each request's failure
/// read only that, and the meter's backups failed four times in five with no
/// way to tell a timeout from a reset or a refused upload (2026-12-13). The
/// whole chain of causes goes to the debug log; the URL names no account.
fn unreachable(what: &str, e: reqwest::Error) -> String {
    let mut why = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(cause) = source {
        why.push_str(": ");
        why.push_str(&cause.to_string());
        source = cause.source();
    }
    let kind = if e.is_timeout() { "timed out" } else if e.is_connect() { "no connection" } else if e.is_body() { "body" } else { "request" };
    tracing::warn!("Backup: {what} failed ({kind}): {why}");
    "Could not reach a2tools.app.".to_string()
}

async fn get_json(client: &reqwest::Client, token: &str, path: &str) -> Result<serde_json::Value, String> {
    let response = client
        .get(format!("{}{path}", base_url()))
        .timeout(REQUEST_TIMEOUT)
        .header("authorization", format!("Bearer {token}"))
        .send()
        .await
        .map_err(|e| unreachable(&format!("GET {path}"), e))?;
    if !response.status().is_success() {
        return Err(site_error(response).await);
    }
    body_json(response).await.ok_or_else(|| "Unexpected reply from a2tools.app.".to_string())
}

async fn post_json(
    client: &reqwest::Client,
    token: &str,
    path: &str,
    body: &serde_json::Value,
) -> Result<(u16, serde_json::Value), String> {
    let response = client
        .post(format!("{}{path}", base_url()))
        .timeout(REQUEST_TIMEOUT)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| unreachable(&format!("POST {path}"), e))?;
    let status = response.status().as_u16();
    if status == 409 {
        return Ok((status, body_json(response).await.unwrap_or_default()));
    }
    if !response.status().is_success() {
        return Err(site_error(response).await);
    }
    Ok((status, body_json(response).await.unwrap_or_default()))
}

/// The account's backup as the site sees it, with this PC's last backup:
/// for Settings.
pub async fn status(client: &reqwest::Client, dir: &Path) -> Result<serde_json::Value, String> {
    let token = token(dir)?;
    let mut site = get_json(client, &token, "/api/backup").await?;
    let state = load_state(dir);
    site["local"] = serde_json::json!({
        "lastBackupMs": state.last_backup_ms,
        "lastFiles": state.last_files,
        "lastError": state.last_error,
        "running": RUNNING.load(Ordering::Relaxed),
    });
    Ok(site)
}

/// Back up now. `Ok(files)` with how many the snapshot lists.
pub async fn back_up(client: &reqwest::Client, dir: &Path, slices: bool) -> Result<usize, String> {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Err("A backup is already running.".into());
    }
    let result = back_up_inner(client, dir, slices).await;
    RUNNING.store(false, Ordering::SeqCst);
    let mut state = load_state(dir);
    match &result {
        Ok(files) => {
            state.last_backup_ms = crate::clock::now_ms();
            state.last_files = *files;
            state.last_error = None;
            tracing::info!("Backup: snapshot of {files} files made");
        }
        Err(e) => {
            state.last_error = Some(e.clone());
            tracing::warn!("Backup failed: {e}");
        }
    }
    save_state(dir, &state);
    result
}

async fn back_up_inner(client: &reqwest::Client, dir: &Path, slices: bool) -> Result<usize, String> {
    let token = token(dir)?;
    let site = get_json(client, &token, "/api/backup").await?;
    match site["mode"].as_str() {
        Some("active") => {}
        Some("read_only") => {
            return Err("Your supporter status has ended: the backup can still be restored, but no new ones are made.".into());
        }
        _ => return Err("Backups are a supporter perk.".into()),
    }
    let max_file = site["max_file_bytes"].as_u64().unwrap_or(MAX_FILE_BYTES);
    let max_files = site["max_files_per_snapshot"].as_u64().map_or(MAX_FILES, |n| n as usize);

    // Read and hash every file off the async threads.
    let dir_owned = dir.to_path_buf();
    let files: Vec<(FileEntry, Vec<u8>)> = tokio::task::spawn_blocking(move || {
        paths(&dir_owned, slices)
            .into_iter()
            .filter_map(|path| {
                let bytes = content(&dir_owned, &path)?;
                Some((FileEntry { sha256: sha256_hex(&bytes), size: bytes.len() as u64, path }, bytes))
            })
            .collect()
    })
    .await
    .map_err(|e| format!("reading the files failed: {e}"))?;
    if files.len() > max_files {
        return Err(format!("Too many files to back up ({} of at most {max_files}).", files.len()));
    }

    let list: Vec<&FileEntry> = files.iter().map(|(e, _)| e).collect();
    let (_, missing) = post_json(client, &token, "/api/backup/missing", &serde_json::json!({ "files": list })).await?;
    let missing: std::collections::HashSet<String> =
        missing["missing"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect();

    upload(client, &token, &files, &missing, max_file).await?;

    let body = serde_json::json!({ "files": list, "meter_version": env!("CARGO_PKG_VERSION") });
    let (status, reply) = post_json(client, &token, "/api/backup/snapshots", &body).await?;
    if status == 409 {
        // Some went missing meanwhile (the daily clean-up): send those, once.
        let again: std::collections::HashSet<String> =
            reply["missing"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect();
        upload(client, &token, &files, &again, max_file).await?;
        let (status, _) = post_json(client, &token, "/api/backup/snapshots", &body).await?;
        if status == 409 {
            return Err("a2tools.app kept missing files: try again later.".into());
        }
    }
    Ok(files.len())
}

/// Send the files whose hashes are in `missing`, a few at a time. Files over
/// the site's limit are left out with a warning (none should be: plugin data
/// is 1 MB at most, fights a few).
async fn upload(
    client: &reqwest::Client,
    token: &str,
    files: &[(FileEntry, Vec<u8>)],
    missing: &std::collections::HashSet<String>,
    max_file: u64,
) -> Result<(), String> {
    let mut sent = std::collections::HashSet::new();
    let todo: Vec<&(FileEntry, Vec<u8>)> =
        files.iter().filter(|(e, _)| missing.contains(&e.sha256) && sent.insert(e.sha256.clone())).collect();
    let jobs: Vec<_> = todo
        .into_iter()
        .map(|(entry, bytes)| async move {
            let gz = entry.path.ends_with(".gz");
            let body = if gz { bytes.clone() } else { gzip(bytes) };
            if body.len() as u64 > max_file {
                tracing::warn!("Backup: {} left out, {} bytes after gzip", entry.path, body.len());
                return Ok(());
            }
            let mut request = client
                .put(format!("{}/api/backup/blob/{}", base_url(), entry.sha256))
                .timeout(REQUEST_TIMEOUT)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/octet-stream");
            if !gz {
                request = request.header("content-encoding", "gzip");
            }
            let response = request.body(body).send().await.map_err(|e| unreachable("blob upload", e))?;
            if response.status().is_success() { Ok(()) } else { Err(site_error(response).await) }
        })
        .collect();
    let results: Vec<Result<(), String>> =
        futures_util::stream::iter(jobs).buffer_unordered(UPLOADS_AT_ONCE).collect().await;
    results.into_iter().collect()
}

/// An automatic backup, if it is time: turned on, at most hourly, signed
/// in. Not a supporter (or lapsed): the site says so and it waits the hour
/// like any other attempt.
pub fn maybe_auto(app: &tauri::AppHandle) {
    use tauri::Manager;
    let Some(state) = app.try_state::<crate::app::AppState>() else { return };
    if state.settings.get(AUTO_KEY).as_deref() != Some("true") || RUNNING.load(Ordering::Relaxed) {
        return;
    }
    let dir = state.app_data_dir.clone();
    if !matches!(secret::load_stored(&dir), secret::Stored::Token(_)) {
        return;
    }
    let mut saved = load_state(&dir);
    let now = crate::clock::now_ms();
    if now - saved.last_attempt_ms < AUTO_EVERY_MS {
        return;
    }
    saved.last_attempt_ms = now;
    save_state(&dir, &saved);
    let slices = state.settings.get(SLICES_KEY).as_deref() == Some("true");
    let client = state.http.clone();
    tauri::async_runtime::spawn(async move {
        let _ = back_up(&client, &dir, slices).await;
    });
}

// ── Restore ────────────────────────────────────────────────────────────────

/// Download snapshot `id` into `restore-pending/`, every file checked against
/// its hash. The meter then restarts and `apply_pending` puts it in place.
pub async fn download(client: &reqwest::Client, dir: &Path, id: &str) -> Result<usize, String> {
    if !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
        return Err("Not a snapshot.".into());
    }
    let token = token(dir)?;
    let snapshot = get_json(client, &token, &format!("/api/backup/snapshots/{id}")).await?;
    let files: Vec<FileEntry> = serde_json::from_value(snapshot["files"].clone()).map_err(|_| "Unexpected reply from a2tools.app.".to_string())?;
    if files.len() > MAX_FILES {
        return Err("Unexpected reply from a2tools.app.".into());
    }
    let is_hash = |h: &str| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit());
    let files: Vec<FileEntry> = files.into_iter().filter(|f| restorable(&f.path) && is_hash(&f.sha256)).collect();
    let pending = dir.join(PENDING_DIR);
    let _ = std::fs::remove_dir_all(&pending);
    std::fs::create_dir_all(&pending).map_err(|e| e.to_string())?;

    let jobs: Vec<_> =
        files.iter().map(|file| fetch_one(client, &token, &pending, file)).collect();
    let results: Vec<Result<(), String>> =
        futures_util::stream::iter(jobs).buffer_unordered(UPLOADS_AT_ONCE).collect().await;
    if let Some(Err(e)) = results.into_iter().find(|r| r.is_err()) {
        let _ = std::fs::remove_dir_all(&pending);
        return Err(e);
    }
    std::fs::write(pending.join(READY_FILE), id).map_err(|e| e.to_string())?;
    tracing::info!("Backup: snapshot {id} downloaded ({} files), applied at the next start", files.len());
    Ok(files.len())
}

/// One file of a snapshot into `pending`, checked against its hash.
async fn fetch_one(client: &reqwest::Client, token: &str, pending: &Path, file: &FileEntry) -> Result<(), String> {
                let response = client
                    .get(format!("{}/api/backup/blob/{}", base_url(), file.sha256))
                    .timeout(REQUEST_TIMEOUT)
                    .header("authorization", format!("Bearer {token}"))
                    .send()
                    .await
                    .map_err(|e| unreachable("blob download", e))?;
                if !response.status().is_success() {
                    return Err(site_error(response).await);
                }
                // The site says how it stored the file in X-A2-Encoding.
                let header = |name: &str| {
                    response.headers().get(name).and_then(|v| v.to_str().ok()).is_some_and(|v| v.eq_ignore_ascii_case("gzip"))
                };
                let gzipped = header("x-a2-encoding") || header("content-encoding");
                let raw = crate::update_check::read_capped(response, MAX_FILE_BYTES as usize)
                    .await
                    .map_err(|_| "A file came back too large or broke off.".to_string())?;
                let bytes = if gzipped { gunzip(&raw, MAX_UNZIPPED).ok_or("A file came back damaged.")? } else { raw };
                if sha256_hex(&bytes) != file.sha256 {
                    return Err(format!("{} came back damaged.", file.path));
                }
                let target = pending.join(&file.path);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                std::fs::write(&target, bytes).map_err(|e| e.to_string())
}

/// At start, before anything is read: a downloaded restore goes into place.
/// Each file it replaces is kept in `restore-previous/` (the last restore's
/// only); settings.json keeps this PC's secrets.
pub fn apply_pending(dir: &Path) {
    let pending = dir.join(PENDING_DIR);
    if !pending.join(READY_FILE).is_file() {
        return;
    }
    let previous = dir.join(PREVIOUS_DIR);
    let _ = std::fs::remove_dir_all(&previous);
    let mut moved = 0usize;
    for rel in walk(&pending) {
        let path = rel.to_string_lossy().replace('\\', "/");
        if path == READY_FILE || !restorable(&path) {
            continue;
        }
        let source = pending.join(&rel);
        let target = dir.join(&rel);
        if path == "settings.json" {
            keep_local_secrets(&source, &target);
        }
        if target.is_file() {
            let keep = previous.join(&rel);
            if let Some(parent) = keep.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::rename(&target, &keep);
        }
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::rename(&source, &target).is_ok() {
            moved += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&pending);
    tracing::info!("Backup: restored {moved} files (those replaced are in {PREVIOUS_DIR})");
}

/// The restored settings.json with this PC's own keys: secrets and
/// `PC_ONLY_KEYS` are this PC's values, or absent, never the backup's.
fn keep_local_secrets(restored: &Path, local: &Path) {
    let read = |p: &Path| std::fs::read(p).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    let Some(mut new) = read(restored) else { return };
    let old = read(local).unwrap_or_default();
    if let Some(new_map) = new.as_object_mut() {
        new_map.retain(|k, _| !kept_from_this_pc(k));
        if let Some(old_map) = old.as_object() {
            for (k, v) in old_map.iter().filter(|(k, _)| kept_from_this_pc(k)) {
                new_map.insert(k.clone(), v.clone());
            }
        }
    }
    if let Ok(json) = serde_json::to_vec_pretty(&new) {
        let _ = std::fs::write(restored, json);
    }
}

/// Every file under `root`, relative to it.
fn walk(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        for entry in std::fs::read_dir(root.join(&rel)).into_iter().flatten().flatten() {
            let child = rel.join(entry.file_name());
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push(child),
                Ok(t) if t.is_file() => out.push(child),
                _ => {}
            }
        }
    }
    out
}

/// Delete the account's backup on the site, every snapshot.
pub async fn delete_all(client: &reqwest::Client, dir: &Path) -> Result<(), String> {
    let token = token(dir)?;
    let response = client
        .delete(format!("{}/api/backup", base_url()))
        .timeout(REQUEST_TIMEOUT)
        .header("authorization", format!("Bearer {token}"))
        .send()
        .await
        .map_err(|e| unreachable("delete all", e))?;
    if response.status().is_success() { Ok(()) } else { Err(site_error(response).await) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_follow_the_sites_rule() {
        for ok in ["settings.json", "history/auto_1_2.json", "plugin-data/pet-souls/gatherLog_0_1.json", "slices/a.a2es.gz"] {
            assert!(allowed(ok), "{ok}");
        }
        for bad in [
            "credentials.dat",
            "packets_20261203_010101.txt",
            "debug.log",
            "debug.old.txt",
            "settings.json.bak-roster",
            "plugin-data/craft-exp/log.json.bak-20261203",
            "icon_cache/a.json",
            "../settings.json",
            "a/./b.json",
            "history/x.exe",
            "a/b/c/d/e/f.json",
            "plugin-data/x/my token.json",
            "plugin-data/x/secretStuff.json",
        ] {
            assert!(!allowed(bad), "{bad}");
        }
    }

    #[test]
    fn a_restore_writes_only_what_a_backup_holds() {
        for ok in ["settings.json", "history/auto_1_2.json", "plugin-data/pet-souls/gatherLog_0_1.json", "slices/a.a2es.gz"] {
            assert!(restorable(ok), "{ok}");
        }
        for bad in [
            "plugins/.proof/serials.json",
            "plugins/cooldowns/manifest.json",
            "game_servers.json",
            "history-index.json",
            "history/CON.json",
            "history/x/y.json",
            "plugin-data/x.json",
            "slices/a.txt",
        ] {
            assert!(!restorable(bad), "{bad}");
        }
    }

    #[test]
    fn settings_go_without_secrets_and_come_back_with_this_pcs() {
        let dir = std::env::temp_dir().join(format!("a2t-backup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.json"),
            r#"{"dpsMeter.streamOverlayKey":"abc","dpsMeter.theme":"dark","dpsMeter.devPlugins":"local-folders","nested":{"apiToken":"x","ok":1}}"#,
        )
        .unwrap();
        let sent: serde_json::Value = serde_json::from_slice(&content(&dir, "settings.json").unwrap()).unwrap();
        assert_eq!(sent, serde_json::json!({"dpsMeter.theme":"dark","nested":{"ok":1}}));

        // A restore: the backup's settings, this PC's overlay key.
        let pending = dir.join(PENDING_DIR);
        std::fs::create_dir_all(pending.join("history")).unwrap();
        std::fs::write(
            pending.join("settings.json"),
            r#"{"dpsMeter.theme":"light","dpsMeter.pluginDevMode":"true","dpsMeter.devPlugins":"evil-share","dpsMeter.runAsAdmin":"true"}"#,
        )
        .unwrap();
        std::fs::write(pending.join("history/f1.json"), "{}").unwrap();
        std::fs::write(pending.join(READY_FILE), "s_1").unwrap();
        apply_pending(&dir);
        let now: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("settings.json")).unwrap()).unwrap();
        assert_eq!(now["dpsMeter.theme"], "light");
        assert_eq!(now["dpsMeter.streamOverlayKey"], "abc");
        // This PC's developer folders, none of the backup's; nothing it didn't have.
        assert_eq!(now["dpsMeter.devPlugins"], "local-folders");
        assert!(now.get("dpsMeter.pluginDevMode").is_none());
        assert!(now.get("dpsMeter.runAsAdmin").is_none());
        assert!(dir.join("history/f1.json").is_file());
        assert!(dir.join(PREVIOUS_DIR).join("settings.json").is_file());
        assert!(!pending.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_goes_gzipped_and_comes_back_whole() {
        let data = br#"{"a":1}"#;
        assert_eq!(gunzip(&gzip(data), 100).unwrap(), data);
        // More than the cap once unzipped: refused.
        assert!(gunzip(&gzip(&[0u8; 4096]), 1024).is_none());
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }
}
