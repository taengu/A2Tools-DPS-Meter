//! The meter's own threads as the kernel sees them, for the stall watchdog
//! (`logging::watchdog`, #205): read from /proc/self/task, which needs no
//! rights beyond being the process.

use std::path::PathBuf;

/// One line per thread: id, name, state (R running, S sleeping, D waiting on
/// the disk or a driver, T stopped), the kernel function it waits in, its
/// current system call's number (202 = futex, a lock; 7 = poll; 0/1 = read/
/// write) and the CPU ticks it has used (two snapshots apart show a thread
/// spinning rather than stuck).
pub fn snapshot() -> Option<String> {
    let mut tasks: Vec<PathBuf> = std::fs::read_dir("/proc/self/task").ok()?.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    tasks.sort_by_key(|p| p.file_name().and_then(|n| n.to_str()).and_then(|n| n.parse::<u64>().ok()).unwrap_or(0));
    let mut out = String::new();
    for task in tasks {
        let read = |file: &str| std::fs::read_to_string(task.join(file)).unwrap_or_default();
        let tid = task.file_name().and_then(|n| n.to_str()).unwrap_or("?").to_string();
        let stat = read("stat");
        // Past the name's closing parenthesis: state, ppid, ... utime is the
        // 12th field there, stime the 13th.
        let rest: Vec<&str> = stat.rsplit_once(") ").map(|(_, r)| r.split_whitespace().collect()).unwrap_or_default();
        let state = rest.first().copied().unwrap_or("?");
        let cpu = rest.get(11).and_then(|u| u.parse::<u64>().ok()).unwrap_or(0)
            + rest.get(12).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let wchan = read("wchan");
        let syscall = read("syscall");
        let syscall = syscall.split_whitespace().next().unwrap_or("?");
        out.push_str(&format!(
            "  {tid} {}: {state} wchan={} syscall={syscall} cpu={cpu}\n",
            read("comm").trim(),
            if wchan.is_empty() { "0" } else { wchan.trim() },
        ));
    }
    out.push_str(&children());
    Some(out)
}

/// The meter's child processes, and theirs (WebKit's web processes, where the
/// pages and plugin pages run, sometimes under a sandbox launcher): a line
/// each, as for a thread, with its thread count.
fn children() -> String {
    let me = std::process::id().to_string();
    let mut procs: Vec<(String, String, String)> = Vec::new(); // pid, ppid, stat
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let pid = entry.file_name().to_string_lossy().to_string();
        if !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let stat = std::fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
        let ppid = stat.rsplit_once(") ").and_then(|(_, r)| r.split_whitespace().nth(1)).unwrap_or("").to_string();
        procs.push((pid, ppid, stat));
    }
    let mut family = vec![me];
    let mut out = String::new();
    let mut i = 0;
    while i < family.len() {
        let parent = family[i].clone();
        for (pid, ppid, stat) in &procs {
            if *ppid == parent && !family.contains(pid) {
                family.push(pid.clone());
                let rest: Vec<&str> = stat.rsplit_once(") ").map(|(_, r)| r.split_whitespace().collect()).unwrap_or_default();
                let name = stat.split_once(" (").and_then(|(_, r)| r.rsplit_once(") ")).map(|(n, _)| n).unwrap_or("?");
                let cpu = rest.get(11).and_then(|u| u.parse::<u64>().ok()).unwrap_or(0)
                    + rest.get(12).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                let wchan = std::fs::read_to_string(format!("/proc/{pid}/wchan")).unwrap_or_default();
                out.push_str(&format!(
                    "  child {pid} {name}: {} wchan={} threads={} cpu={cpu}\n",
                    rest.first().copied().unwrap_or("?"),
                    if wchan.is_empty() { "0" } else { wchan.trim() },
                    rest.get(17).copied().unwrap_or("?"),
                ));
            }
        }
        i += 1;
    }
    out
}

/// $XDG_RUNTIME_DIR (/run/user/<uid>): kept in memory, so a write there
/// can't hang on a stalled disk, and it lasts until logout, past a restart.
/// Not when running as root: a `sudo -E` start keeps the player's variable,
/// a folder the player (and anything running as them) can write.
pub fn volatile_dir() -> Option<PathBuf> {
    // SAFETY: geteuid takes no parameters and returns the effective user ID.
    if unsafe { libc::geteuid() } == 0 {
        return None;
    }
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    dir.is_dir().then_some(dir)
}

/// The watchdog's report file, to read (`append` false) or add to (made
/// 0600 if new), only if it is a regular file of this user's: not through a
/// symlink (O_NOFOLLOW), and a FIFO or device neither blocks the open
/// (O_NONBLOCK) nor passes the check. Security review of 2.1.20: a planted
/// link would have had an earlier run's "reports" copied into debug.log, or
/// a stall appended to whatever it named.
pub fn open_report(path: &std::path::Path, append: bool) -> Option<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let mut options = std::fs::OpenOptions::new();
    if append {
        options.create(true).append(true).mode(0o600);
    } else {
        options.read(true);
    }
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    // SAFETY: geteuid takes no parameters and returns the effective user ID.
    let me = unsafe { libc::geteuid() };
    (meta.file_type().is_file() && meta.uid() == me).then_some(file)
}
