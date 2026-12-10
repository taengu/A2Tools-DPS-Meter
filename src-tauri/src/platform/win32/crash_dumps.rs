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
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegGetValueW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, RRF_RT_REG_DWORD,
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

/// Whether Windows keeps dumps of the meter (anyone may read the key).
pub fn enabled() -> bool {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `value` and `size` outlive the call, and `size` is `value`'s.
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE, &key_path(), w!("DumpType"), RRF_RT_REG_DWORD, None,
            Some(&mut value as *mut u32 as *mut _), Some(&mut size),
        )
    };
    read == ERROR_SUCCESS
}

/// Set the key as administrator (the elevated copy, or a meter run as one).
fn write(on: bool) -> Result<(), String> {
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
