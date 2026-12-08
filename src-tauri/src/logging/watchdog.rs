//! The stall watchdog (#205): a thread of its own that checks every 2 s that
//! the meter's parts still run, and says which one stopped, and since when.
//!
//! Watched: the UI thread (asked to answer; it also hands every event, the
//! plugins' once-a-second clock among them, to the pages), the async runtime
//! (asked to answer), packet handling (busy on one packet too long), the
//! plugin-events thread (busy, or not coming round) and the writes to
//! debug.log and the packet log (one write not returning). A report goes to
//! its own file, in memory where the OS has such a folder (Linux:
//! $XDG_RUNTIME_DIR), so a stalled disk can't hold the report up as it would
//! debug.log; it is also put in debug.log when that can be written, and the
//! next start copies an earlier run's reports into debug.log, so a log report
//! sent after a restart carries them. With the report, each thread as the OS
//! sees it (Linux: state, what it waits in, its system call, CPU used).
//!
//! The watchdog itself late by far more than its 2 s means the whole process
//! was paused (stopped, or the PC asleep), which is said too.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tauri::Manager;

const CHECK_EVERY: Duration = Duration::from_secs(2);
/// A part this long without answering, or this long on one thing, is stalled.
const STALL_MS: u64 = 10_000;
/// While a stall lasts, the threads again after this long (spinning or stuck).
const AGAIN_MS: u64 = 30_000;
const FILE: &str = "a2tools-watchdog.log";
/// The report file's most; past it, it starts over.
const MAX_FILE_BYTES: u64 = 512 * 1024;

fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    // +1: 0 means "not busy / not waiting".
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Something busy since a moment (0 = not), on a stage named by number.
pub struct Busy {
    since: AtomicU64,
    stage: AtomicU8,
}

impl Busy {
    const fn new() -> Self {
        Self { since: AtomicU64::new(0), stage: AtomicU8::new(0) }
    }
    /// Busy from now (or still, on another stage: the clock restarts).
    pub fn enter(&self, stage: u8) {
        self.stage.store(stage, Ordering::Relaxed);
        self.since.store(now_ms(), Ordering::Relaxed);
    }
    pub fn leave(&self) {
        self.since.store(0, Ordering::Relaxed);
    }
    fn busy_for(&self, now: u64) -> Option<(u64, u8)> {
        let since = self.since.load(Ordering::Relaxed);
        (since != 0).then(|| (now.saturating_sub(since), self.stage.load(Ordering::Relaxed)))
    }
}

/// Packet handling (capture_dispatcher): stages below.
pub static DISPATCH: Busy = Busy::new();
pub const DISPATCH_PACKET: u8 = 1;
pub const DISPATCH_PACKET_LOG: u8 = 2;
pub const DISPATCH_PARSE: u8 = 3;
pub const DISPATCH_WINDOW_CHECK: u8 = 4;
/// The plugin-events thread (plugins/mod.rs): busy sending events or the
/// once-a-second clock (Event Timers counts from it), and when it last came
/// round its loop (it waits a second at most).
pub static PLUGINS: Busy = Busy::new();
pub const PLUGINS_EVENTS: u8 = 1;
pub const PLUGINS_CLOCK: u8 = 2;
static PLUGINS_ROUND: AtomicU64 = AtomicU64::new(0);
/// Called each time round the plugin-events loop.
pub fn plugins_round() {
    PLUGINS_ROUND.store(now_ms(), Ordering::Relaxed);
}
/// Called once the clock has been handed out to the pages.
pub fn clock_sent() {
    CLOCK_SENT.store(now_ms(), Ordering::Relaxed);
}
/// Each plugin page's last answer to the clock (`plugin_alive`).
static PAGES: std::sync::Mutex<Vec<(String, u64)>> = std::sync::Mutex::new(Vec::new());
/// A page this long without answering, while the clock goes out, is stalled;
/// past FORGET_PAGE_MS it is taken for closed (turned off, uninstalled).
const PAGE_STALL_MS: u64 = 20_000;
const FORGET_PAGE_MS: u64 = 10 * 60_000;
pub fn page_alive(id: &str) {
    let now = now_ms();
    let mut pages = PAGES.lock().unwrap_or_else(|p| p.into_inner());
    match pages.iter_mut().find(|(p, _)| p == id) {
        Some(page) => page.1 = now,
        None => pages.push((id.to_string(), now)),
    }
}
/// When the clock last went out to the pages.
static CLOCK_SENT: AtomicU64 = AtomicU64::new(0);
/// A write to debug.log (logger), and to the packet log.
pub static DEBUG_WRITE: Busy = Busy::new();
pub static PACKET_WRITE: Busy = Busy::new();

/// A part asked to answer: since when it was asked and hasn't (0 = answered).
static MAIN_ASKED: AtomicU64 = AtomicU64::new(0);
static ASYNC_ASKED: AtomicU64 = AtomicU64::new(0);
/// When each last answered.
static MAIN_ANSWERED: AtomicU64 = AtomicU64::new(0);
static ASYNC_ANSWERED: AtomicU64 = AtomicU64::new(0);

static STARTED: AtomicBool = AtomicBool::new(false);
/// Whether it checks now (Settings → Advanced): off pauses it, no restart.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// The setting (Advanced): "true" or "false"; unset, `enabled_by_default`.
pub const SETTING: &str = "dpsMeter.watchdogEnabled";

/// Off in releases unless a player turns it on; on in test builds
/// (`2.1.20-watch2`), handed out to track a problem down.
pub fn enabled_by_default() -> bool {
    env!("CARGO_PKG_VERSION").contains('-')
}

/// Whether the saved setting turns it on.
pub fn wanted(setting: Option<&str>) -> bool {
    match setting {
        Some(v) => v == "true",
        None => enabled_by_default(),
    }
}

/// Turn it on (starting it the first time) or off.
pub fn set_enabled(app: &tauri::AppHandle, log_dir: &Path, on: bool) {
    if on {
        start(app.clone(), log_dir.to_path_buf());
    } else if ENABLED.swap(false, Ordering::SeqCst) {
        tracing::info!("Watchdog: off");
    }
}

fn dispatch_stage(stage: u8) -> &'static str {
    match stage {
        DISPATCH_PACKET_LOG => "writing it to the packet log",
        DISPATCH_PARSE => "parsing it",
        DISPATCH_WINDOW_CHECK => "checking the game is running",
        _ => "handling it",
    }
}

/// What is stalled now, a line each (none: all well).
fn stalls(now: u64) -> Vec<String> {
    let mut out = Vec::new();
    let asked = |a: &AtomicU64| {
        let at = a.load(Ordering::Relaxed);
        (at != 0 && now.saturating_sub(at) >= STALL_MS).then(|| now.saturating_sub(at))
    };
    if let Some(ms) = asked(&MAIN_ASKED) {
        out.push(format!("the UI thread has not answered for {:.1} s", ms as f64 / 1000.0));
    }
    if let Some(ms) = asked(&ASYNC_ASKED) {
        out.push(format!("the async runtime has not answered for {:.1} s", ms as f64 / 1000.0));
    }
    if let Some((ms, stage)) = DISPATCH.busy_for(now).filter(|(ms, _)| *ms >= STALL_MS) {
        out.push(format!("packet handling has been on one packet for {:.1} s, {}", ms as f64 / 1000.0, dispatch_stage(stage)));
    }
    if let Some((ms, stage)) = PLUGINS.busy_for(now).filter(|(ms, _)| *ms >= STALL_MS) {
        let what = if stage == PLUGINS_CLOCK { "sending the clock (Event Timers counts from it)" } else { "sending events" };
        out.push(format!("the plugin-events thread has been {what} for {:.1} s", ms as f64 / 1000.0));
    } else {
        let round = PLUGINS_ROUND.load(Ordering::Relaxed);
        if round != 0 && now.saturating_sub(round) >= STALL_MS {
            out.push(format!("the plugin-events thread has not come round for {:.1} s", now.saturating_sub(round) as f64 / 1000.0));
        }
    }
    if let Some((ms, _)) = DEBUG_WRITE.busy_for(now).filter(|(ms, _)| *ms >= STALL_MS) {
        out.push(format!("a write to debug.log has not returned for {:.1} s (the disk?)", ms as f64 / 1000.0));
    }
    if let Some((ms, _)) = PACKET_WRITE.busy_for(now).filter(|(ms, _)| *ms >= STALL_MS) {
        out.push(format!("a write to the packet log has not returned for {:.1} s (the disk?)", ms as f64 / 1000.0));
    }
    out
}

/// Plugin pages silent past PAGE_STALL_MS while the clock still goes out
/// (else the clock is the stall): their ids and how long.
fn quiet_pages(now: u64) -> Vec<(String, u64)> {
    if now.saturating_sub(CLOCK_SENT.load(Ordering::Relaxed)) >= 3_000 {
        return Vec::new();
    }
    let mut pages = PAGES.lock().unwrap_or_else(|p| p.into_inner());
    pages.retain(|(_, at)| now.saturating_sub(*at) < FORGET_PAGE_MS);
    pages.iter().map(|(id, at)| (id.clone(), now.saturating_sub(*at))).filter(|(_, ms)| *ms >= PAGE_STALL_MS).collect()
}

/// Of the quiet pages, those whose page still exists (its window, or its tab
/// in the dock): a plugin turned off, or a docked one closed, stopped its page
/// and is forgotten, not a stall. Asked on a thread of its own, waited on 1 s
/// at most: what it reads has locks of its own, and a stuck one must not stop
/// the watchdog; then all are kept, said as not checked.
fn running_pages(app: &tauri::AppHandle, quiet: Vec<(String, u64)>) -> Vec<String> {
    if quiet.is_empty() {
        return Vec::new();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let ids: Vec<String> = quiet.iter().map(|(id, _)| id.clone()).collect();
    let handle = app.clone();
    let _ = std::thread::Builder::new().name("watchdog-pages".into()).spawn(move || {
        let docked = crate::plugins::dock::members(&handle);
        let running: Vec<String> = ids
            .into_iter()
            .filter(|id| docked.contains(id) || handle.get_webview_window(&format!("plugin-{id}")).is_some())
            .collect();
        let _ = tx.send(running);
    });
    let gone = |running: &[String]| {
        PAGES.lock().unwrap_or_else(|p| p.into_inner()).retain(|(id, _)| !quiet.iter().any(|(q, _)| q == id) || running.contains(id));
    };
    match rx.recv_timeout(Duration::from_secs(1)) {
        Ok(running) => {
            gone(&running);
            quiet
                .iter()
                .filter(|(id, _)| running.contains(id))
                .map(|(id, ms)| format!("plugin page {id} has not answered the clock for {:.1} s (the clock still goes out)", *ms as f64 / 1000.0))
                .collect()
        }
        Err(_) => quiet
            .iter()
            .map(|(id, ms)| format!("plugin page {id} has not answered the clock for {:.1} s (whether it is still open could not be checked)", *ms as f64 / 1000.0))
            .collect(),
    }
}

fn report_path(log_dir: &Path) -> PathBuf {
    crate::platform::threads::volatile_dir().unwrap_or_else(|| log_dir.to_path_buf()).join(FILE)
}

/// To the report file (never blocking on debug.log), and to debug.log too.
fn report(path: &Path, lines: &[String]) {
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let mut text = String::new();
    for line in lines {
        text.push_str(&format!("{stamp} {line}\n"));
    }
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file() && m.len() > MAX_FILE_BYTES) {
        let _ = std::fs::remove_file(path);
    }
    // Only a plain file of this user's, never through a link (platform).
    if let Some(mut f) = crate::platform::threads::open_report(path, true) {
        let _ = f.write_all(text.as_bytes());
    }
    for line in lines {
        tracing::warn!("Watchdog: {line}");
    }
}

fn with_threads(mut lines: Vec<String>) -> Vec<String> {
    if let Some(threads) = crate::platform::threads::snapshot() {
        lines.push(format!("threads:\n{}", threads.trim_end()));
    }
    lines
}

/// An earlier run's reports into debug.log (once debug logging is on), so a
/// log report sent after restarting a stuck meter has them.
fn carry_over(path: &Path) {
    // Only a plain file of this user's (platform), and no more of it than
    // the file is ever let grow to.
    let Some(file) = crate::platform::threads::open_report(path, false) else { return };
    let mut bytes = Vec::new();
    if std::io::Read::read_to_end(&mut std::io::Read::take(file, MAX_FILE_BYTES), &mut bytes).is_err() {
        return;
    }
    let text = String::from_utf8_lossy(&bytes);
    if text.trim().is_empty() || !super::logger::is_debug_enabled() {
        return;
    }
    tracing::warn!("Watchdog: reports from before this start ({}):\n{}", path.display(), text.trim_end());
    let _ = std::fs::rename(path, path.with_extension("old.log"));
}

/// Starts the watchdog (once). `log_dir`: where debug.log is.
pub fn start(app: tauri::AppHandle, log_dir: PathBuf) {
    if !ENABLED.swap(true, Ordering::SeqCst) && STARTED.load(Ordering::SeqCst) {
        tracing::info!("Watchdog: on again");
    }
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let path = report_path(&log_dir);
    let _ = std::thread::Builder::new().name("watchdog".into()).spawn(move || {
        carry_over(&path);
        tracing::info!(
            "Watchdog: on (the UI thread, async runtime, packet handling and log writes, every {} s; reports to {})",
            CHECK_EVERY.as_secs(),
            path.display()
        );
        let mut last_loop = now_ms();
        // When the current stall was first reported, and last snapshotted.
        let mut stalled_since: Option<u64> = None;
        let mut last_snapshot = 0u64;
        let mut was_off = false;
        loop {
            std::thread::sleep(CHECK_EVERY);
            let now = now_ms();
            // Turned off (Advanced): nothing checked until it is on again,
            // then a round to start afresh, so the time it was off isn't
            // taken for a stall.
            if !ENABLED.load(Ordering::SeqCst) {
                was_off = true;
                continue;
            }
            if was_off {
                was_off = false;
                last_loop = now;
                stalled_since = None;
                for (asked, answered) in [(&MAIN_ASKED, &MAIN_ANSWERED), (&ASYNC_ASKED, &ASYNC_ANSWERED)] {
                    asked.store(0, Ordering::SeqCst);
                    answered.store(now, Ordering::Relaxed);
                }
                continue;
            }
            let late = now.saturating_sub(last_loop).saturating_sub(CHECK_EVERY.as_millis() as u64);
            last_loop = now;
            if late >= STALL_MS {
                report(&path, &[format!(
                    "the whole meter was paused for {:.1} s, this watchdog too (the process stopped, or the PC asleep)",
                    late as f64 / 1000.0
                )]);
                // Every part was paused alike: ask them all afresh.
                for a in [&MAIN_ASKED, &ASYNC_ASKED] {
                    if a.load(Ordering::Relaxed) != 0 {
                        a.store(now, Ordering::Relaxed);
                    }
                }
                continue;
            }

            // Ask the UI thread and the async runtime to answer, unless the
            // last question is still unanswered (asking again would pile up).
            if MAIN_ASKED.compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                let asked = app.run_on_main_thread(|| {
                    MAIN_ANSWERED.store(now_ms(), Ordering::Relaxed);
                    MAIN_ASKED.store(0, Ordering::SeqCst);
                });
                if asked.is_err() {
                    MAIN_ASKED.store(0, Ordering::SeqCst);
                }
            }
            if ASYNC_ASKED.compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                tauri::async_runtime::spawn(async {
                    ASYNC_ANSWERED.store(now_ms(), Ordering::Relaxed);
                    ASYNC_ASKED.store(0, Ordering::SeqCst);
                });
            }

            let now = now_ms();
            let mut found = stalls(now);
            found.extend(running_pages(&app, quiet_pages(now)));
            match (found.is_empty(), stalled_since) {
                (false, None) => {
                    stalled_since = Some(now);
                    last_snapshot = now;
                    let mut lines = vec![format!("STALL: {}", found.join("; "))];
                    lines.push(format!(
                        "last answers: UI thread {:.1} s ago, async runtime {:.1} s ago, plugin-events round {:.1} s ago",
                        now.saturating_sub(MAIN_ANSWERED.load(Ordering::Relaxed)) as f64 / 1000.0,
                        now.saturating_sub(ASYNC_ANSWERED.load(Ordering::Relaxed)) as f64 / 1000.0,
                        now.saturating_sub(PLUGINS_ROUND.load(Ordering::Relaxed)) as f64 / 1000.0
                    ));
                    report(&path, &with_threads(lines));
                }
                (false, Some(_)) if now.saturating_sub(last_snapshot) >= AGAIN_MS => {
                    last_snapshot = now;
                    report(&path, &with_threads(vec![format!("still stalled: {}", found.join("; "))]));
                }
                (true, Some(since)) => {
                    stalled_since = None;
                    report(&path, &[format!("recovered after {:.1} s", now.saturating_sub(since) as f64 / 1000.0)]);
                }
                _ => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_setting_turns_it_on_and_off_else_the_build_decides() {
        assert!(wanted(Some("true")));
        assert!(!wanted(Some("false")));
        assert!(!wanted(Some("")));
        assert_eq!(wanted(None), enabled_by_default());
        assert_eq!(enabled_by_default(), env!("CARGO_PKG_VERSION").contains('-'));
    }

    #[test]
    fn the_report_file_is_only_ever_a_plain_file() {
        let dir = std::env::temp_dir().join(format!("a2t-watchdog-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A folder where the file should be: neither read nor written.
        let folder = dir.join("as-folder.log");
        std::fs::create_dir(&folder).unwrap();
        assert!(crate::platform::threads::open_report(&folder, false).is_none());
        assert!(crate::platform::threads::open_report(&folder, true).is_none());
        // A plain file: made, added to, read back.
        let file = dir.join("plain.log");
        let mut f = crate::platform::threads::open_report(&file, true).expect("made");
        f.write_all(b"stall\n").unwrap();
        drop(f);
        let mut text = String::new();
        std::io::Read::read_to_string(&mut crate::platform::threads::open_report(&file, false).expect("read"), &mut text).unwrap();
        assert_eq!(text, "stall\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn busy_reports_only_past_the_limit() {
        let b = Busy::new();
        assert!(b.busy_for(now_ms()).is_none());
        b.enter(DISPATCH_PARSE);
        let (ms, stage) = b.busy_for(now_ms() + STALL_MS).unwrap();
        assert!(ms >= STALL_MS);
        assert_eq!(stage, DISPATCH_PARSE);
        b.leave();
        assert!(b.busy_for(now_ms()).is_none());
    }

    #[test]
    fn a_stalled_dispatch_names_its_stage() {
        DISPATCH.enter(DISPATCH_PACKET_LOG);
        let found = stalls(now_ms() + STALL_MS + 1);
        DISPATCH.leave();
        assert!(found.iter().any(|l| l.contains("packet log")), "{found:?}");
    }
}
