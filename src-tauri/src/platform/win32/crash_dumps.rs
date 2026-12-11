//! Crash dumps, kept by Windows Error Reporting: with Settings → Advanced →
//! Save crash dumps on, Windows writes a small dump of the meter when it
//! crashes, to `%LOCALAPPDATA%\CrashDumps`, and Send Logs to Dev sends the
//! newest. The meter can't write one itself for the crashes that matter: a
//! Rust abort and heap corruption both end the process by fail-fast, which
//! skips any handler of its own (Kenski, 2026-12-11: c000001d, c0000374).
//!
//! The setting is WER's `LocalDumps` key for the meter's exe, under HKLM, so
//! changing it takes an administrator: the meter starts itself elevated with
//! `ELEVATED_ARG` and that copy only writes the key and exits. No file or
//! command line the player's account could change is run as administrator.

use std::path::PathBuf;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW, HKEY,
    HKEY_LOCAL_MACHINE, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};

/// The argument that makes the meter only set the key (`on` or `off`) and exit.
const ELEVATED_ARG: &str = "--set-crash-dumps";

/// A custom dump (`CUSTOM_DUMP_FLAGS`), not a full one: a full dump of the
/// meter is hundreds of MB.
const DUMP_TYPE_CUSTOM: u32 = 0;
/// The threads' stacks and the loaded modules, plus what a heap corruption
/// needs to be read: the memory the stacks point into, the handles, and the
/// threads' and process's own data. A few MB.
/// MiniDumpWithHandleData 0x4 | WithUnloadedModules 0x20 |
/// WithIndirectlyReferencedMemory 0x40 | WithProcessThreadData 0x100 |
/// WithThreadInfo 0x1000.
const CUSTOM_DUMP_FLAGS: u32 = 0x4 | 0x20 | 0x40 | 0x100 | 0x1000;
/// Windows keeps this many, deleting the oldest.
const DUMP_COUNT: u32 = 3;

pub fn supported() -> bool {
    true
}

fn exe_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "a2tools-dps-meter.exe".into())
}

fn key_path() -> HSTRING {
    HSTRING::from(format!(r"SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps\{}", exe_name()))
}

/// Windows' page heap for the meter (2.1.23 on), beside the dumps: each heap
/// block's allocation is recorded with its call stack, so a dump of a heap
/// corruption says which code allocated the block that was overrun, not only
/// where Windows noticed. Kenski's (2026-12-11) showed a plugin's JSON run 8
/// bytes past its block into the next one's header, and nothing in the
/// meter's own code that could have written it.
///
/// `GlobalFlag` in the exe's Image File Execution Options, as `gflags` sets
/// it: FLG_HEAP_PAGE_ALLOCS 0x02000000 | FLG_USER_STACK_TRACE_DB 0x1000.
/// `PageHeapFlags` 0x2: normal page heap (not full: a guard page for each
/// block would take GBs here) with the allocation stacks. Read when the
/// meter starts, so it takes effect from the next start.
const PAGE_HEAP_GLOBAL_FLAG: u32 = 0x0200_1000;
const PAGE_HEAP_FLAGS: u32 = 0x2;

fn options_path() -> HSTRING {
    HSTRING::from(format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\{}", exe_name()))
}

fn read_dword(key: &HSTRING, name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `value` and `size` outlive the call, and `size` is `value`'s.
    let read = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, key, name, RRF_RT_REG_DWORD, None, Some(&mut value as *mut u32 as *mut _), Some(&mut size))
    };
    (read == ERROR_SUCCESS).then_some(value)
}

/// `GlobalFlag`, a hex string ("0x02001000") as `gflags` writes it.
fn global_flag() -> Option<u32> {
    let mut text = [0u16; 32];
    let mut size = std::mem::size_of_val(&text) as u32;
    // SAFETY: `text` and `size` outlive the call, and `size` is `text`'s.
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE, &options_path(), w!("GlobalFlag"), RRF_RT_REG_SZ, None,
            Some(text.as_mut_ptr().cast()), Some(&mut size),
        )
    };
    if read != ERROR_SUCCESS {
        return None;
    }
    let text = String::from_utf16_lossy(&text[..(size as usize / 2)]);
    let text = text.trim_end_matches('\0').trim();
    u32::from_str_radix(text.trim_start_matches("0x").trim_start_matches("0X"), 16).ok()
}

/// Whether Windows keeps dumps of the meter (anyone may read the key).
pub fn keeps_dumps() -> bool {
    read_dword(&key_path(), w!("DumpType")).is_some()
}

fn page_heap_on() -> bool {
    global_flag().is_some_and(|f| f & PAGE_HEAP_GLOBAL_FLAG == PAGE_HEAP_GLOBAL_FLAG)
        && read_dword(&options_path(), w!("PageHeapFlags")) == Some(PAGE_HEAP_FLAGS)
}

/// Crash diagnostics on: the dumps and the page heap both.
pub fn enabled() -> bool {
    keeps_dumps() && page_heap_on()
}

/// A meter whose dumps were turned on before 2.1.23 has no page heap yet: a
/// meter run as administrator adds it at start (it then counts from the start
/// after). Without administrator the switch reads off until turned on again.
/// True when it was added.
pub fn complete_at_start() -> bool {
    if !keeps_dumps() || page_heap_on() || !super::admin::is_admin() {
        return false;
    }
    match write_page_heap(true) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("Crash diagnostics: could not add the page heap: {e}");
            false
        }
    }
}

/// The page heap values on or off; others in the exe's options are left.
fn write_page_heap(on: bool) -> Result<(), String> {
    let key = options_path();
    // SAFETY: plain registry calls; the handle opened here is closed here.
    unsafe {
        let mut handle = HKEY::default();
        let opened = if on {
            RegCreateKeyExW(HKEY_LOCAL_MACHINE, &key, None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut handle, None)
        } else {
            RegOpenKeyExW(HKEY_LOCAL_MACHINE, &key, None, KEY_SET_VALUE, &mut handle)
        };
        if opened == ERROR_FILE_NOT_FOUND && !on {
            return Ok(());
        }
        if opened != ERROR_SUCCESS {
            return Err(format!("{opened:?}"));
        }
        let results: Vec<_> = if on {
            let text: Vec<u8> = format!("0x{PAGE_HEAP_GLOBAL_FLAG:08x}")
                .encode_utf16()
                .chain(std::iter::once(0))
                .flat_map(u16::to_le_bytes)
                .collect();
            vec![
                RegSetValueExW(handle, w!("GlobalFlag"), None, REG_SZ, Some(&text)),
                RegSetValueExW(handle, w!("PageHeapFlags"), None, REG_DWORD, Some(&PAGE_HEAP_FLAGS.to_le_bytes())),
            ]
        } else {
            [w!("GlobalFlag"), w!("PageHeapFlags")]
                .into_iter()
                .map(|name| RegDeleteValueW(handle, name))
                .filter(|r| *r != ERROR_FILE_NOT_FOUND)
                .collect()
        };
        let _ = RegCloseKey(handle);
        if let Some(failed) = results.iter().find(|r| **r != ERROR_SUCCESS) {
            return Err(format!("{failed:?}"));
        }
    }
    Ok(())
}

/// Set the keys as administrator (the elevated copy, or a meter run as one).
fn write(on: bool) -> Result<(), String> {
    write_page_heap(on)?;
    let key = key_path();
    // SAFETY: plain registry calls; the handle opened here is closed here.
    unsafe {
        if !on {
            let gone = RegDeleteKeyW(HKEY_LOCAL_MACHINE, &key);
            return if gone == ERROR_SUCCESS || gone == ERROR_FILE_NOT_FOUND { Ok(()) } else { Err(format!("{gone:?}")) };
        }
        let mut handle = HKEY::default();
        let made = RegCreateKeyExW(
            HKEY_LOCAL_MACHINE, &key, None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None,
            &mut handle, None,
        );
        if made != ERROR_SUCCESS {
            return Err(format!("{made:?}"));
        }
        let results = [
            RegSetValueExW(handle, w!("DumpType"), None, REG_DWORD, Some(&DUMP_TYPE_CUSTOM.to_le_bytes())),
            RegSetValueExW(handle, w!("CustomDumpFlags"), None, REG_DWORD, Some(&CUSTOM_DUMP_FLAGS.to_le_bytes())),
            RegSetValueExW(handle, w!("DumpCount"), None, REG_DWORD, Some(&DUMP_COUNT.to_le_bytes())),
        ];
        let _ = RegCloseKey(handle);
        if let Some(failed) = results.iter().find(|r| **r != ERROR_SUCCESS) {
            return Err(format!("{failed:?}"));
        }
    }
    Ok(())
}

/// Turn crash dumps on or off. Windows asks for administrator first, unless
/// the meter already runs as one. Ok(false) when that prompt was refused.
pub fn set(on: bool) -> Result<bool, String> {
    if super::admin::is_admin() {
        return write(on).map(|()| true);
    }
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let file: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let params: Vec<u16> =
        format!("{ELEVATED_ARG} {}", if on { "on" } else { "off" }).encode_utf16().chain(std::iter::once(0)).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: `info` and the strings it points to live across the calls; the
    // process handle it returns is waited on and closed here.
    unsafe {
        match ShellExecuteExW(&mut info) {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => return Ok(false),
            Err(e) => return Err(e.to_string()),
        }
        if info.hProcess.is_invalid() {
            return Err("the administrator copy didn't start".into());
        }
        WaitForSingleObject(info.hProcess, 30_000);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        if code != 0 {
            return Err(format!("the administrator copy failed ({code})"));
        }
    }
    Ok(true)
}

/// The elevated copy: when started with `ELEVATED_ARG`, set the key and give
/// the exit code to end with (0 done, 1 failed). None for a normal start.
pub fn elevated_request() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    let at = args.iter().position(|a| a == ELEVATED_ARG)?;
    let on = match args.get(at + 1).map(String::as_str) {
        Some("on") => true,
        Some("off") => false,
        _ => return Some(1),
    };
    Some(if write(on).is_ok() { 0 } else { 1 })
}

/// The newest dump Windows kept of the meter, and when it was written: under
/// `%LOCALAPPDATA%\CrashDumps`, named `<exe>.<pid>.dmp`.
pub fn newest() -> Option<(PathBuf, std::time::SystemTime)> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("CrashDumps");
    let prefix = format!("{}.", exe_name().to_ascii_lowercase());
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            name.starts_with(&prefix) && name.ends_with(".dmp")
        })
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            (meta.is_file() && meta.len() > 0).then(|| Some((e.path(), meta.modified().ok()?)))?
        })
        .max_by_key(|(_, at)| *at)
}
