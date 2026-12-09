//! Whether the game shows its mouse cursor, under Proton: the Linux half of
//! `window_detector::cursor_shown` (see `game_menus`).
//!
//! The game is an X window (Wine's X11 driver, on XWayland or X11). Wine
//! hides the cursor by giving the window an empty one (a 1x1 cursor with no
//! visible pixel), so the X cursor's image says whether it shows (XFixes).
//! That image is whatever window the pointer is over, so it counts only over
//! the game's own window: found from the pointer down through the windows
//! under it, by its class (`aion2.exe`) or its process (`_NET_WM_PID`).
//!
//! libX11 and libXfixes are loaded at run time (x11-dl), on a connection of
//! this thread's own: `game_menus` asks from one thread only.

use std::ffi::CStr;
use std::os::raw::{c_int, c_uchar, c_ulong};

use x11_dl::{xfixes, xlib};

struct Conn {
    x: xlib::Xlib,
    fixes: xfixes::Xlib,
    display: *mut xlib::Display,
    pid_atom: xlib::Atom,
    /// `_NET_ACTIVE_WINDOW`, 0 where the server has no such atom.
    active_atom: xlib::Atom,
    /// The Alt keys' keycodes (Alt_L, Alt_R), 0 where there is none.
    alt_codes: [u8; 2],
}

impl Drop for Conn {
    fn drop(&mut self) {
        unsafe { (self.x.XCloseDisplay)(self.display) };
    }
}

thread_local! {
    static CONN: Option<Conn> = open();
}

/// An Xlib error handler, as `XSetErrorHandler` takes and returns it.
type ErrorHandler = Option<unsafe extern "C" fn(*mut xlib::Display, *mut xlib::XErrorEvent) -> c_int>;

/// X errors on this connection are ignored: a window that closes between
/// `XQueryPointer` and reading its class or process (asked ten times a
/// second) gives BadWindow, and Xlib's default handler ends the program.
/// The handler is the process's, so errors on any other connection (GTK's)
/// go on to the one installed before.
static OUR_DISPLAY: std::sync::atomic::AtomicPtr<xlib::Display> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static PREVIOUS_HANDLER: std::sync::OnceLock<ErrorHandler> = std::sync::OnceLock::new();

unsafe extern "C" fn on_x_error(display: *mut xlib::Display, event: *mut xlib::XErrorEvent) -> c_int {
    if display == OUR_DISPLAY.load(std::sync::atomic::Ordering::Relaxed) {
        return 0;
    }
    match PREVIOUS_HANDLER.get().copied().flatten() {
        // SAFETY: the handler Xlib had before ours, called as Xlib would.
        Some(previous) => unsafe { previous(display, event) },
        None => 0,
    }
}

fn open() -> Option<Conn> {
    let x = xlib::Xlib::open().ok()?;
    let fixes = xfixes::Xlib::open().ok()?;
    let display = unsafe { (x.XOpenDisplay)(std::ptr::null()) };
    if display.is_null() {
        return None;
    }
    OUR_DISPLAY.store(display, std::sync::atomic::Ordering::Relaxed);
    // SAFETY: installs a handler for the process; see `on_x_error`.
    let previous = unsafe { (x.XSetErrorHandler)(Some(on_x_error)) };
    let _ = PREVIOUS_HANDLER.set(previous);
    let mut conn = Conn { x, fixes, display, pid_atom: 0, active_atom: 0, alt_codes: [0; 2] };
    let (mut event_base, mut error_base) = (0, 0);
    let (mut major, mut minor): (c_int, c_int) = (4, 0);
    let ok = unsafe {
        (conn.fixes.XFixesQueryExtension)(display, &mut event_base, &mut error_base) != 0
            && (conn.fixes.XFixesQueryVersion)(display, &mut major, &mut minor) != 0
    };
    if !ok {
        tracing::info!("Game menus: no XFixes on this X display; the game's cursor cannot be read");
        return None;
    }
    conn.pid_atom = unsafe { (conn.x.XInternAtom)(display, c"_NET_WM_PID".as_ptr(), xlib::True) };
    conn.active_atom = unsafe { (conn.x.XInternAtom)(display, c"_NET_ACTIVE_WINDOW".as_ptr(), xlib::True) };
    // XK_Alt_L, XK_Alt_R.
    for (slot, sym) in conn.alt_codes.iter_mut().zip([0xffe9u64, 0xffea]) {
        *slot = unsafe { (conn.x.XKeysymToKeycode)(display, sym as xlib::KeySym) };
    }
    Some(conn)
}

/// Whether an Alt key is down (`XQueryKeymap`). `None` with no X display.
pub fn alt_held() -> Option<bool> {
    CONN.with(|conn| {
        let c = conn.as_ref()?;
        let mut keys = [0 as std::os::raw::c_char; 32];
        unsafe { (c.x.XQueryKeymap)(c.display, keys.as_mut_ptr()) };
        Some(c.alt_codes.iter().filter(|&&k| k != 0).any(|&k| (keys[k as usize / 8] as u8 >> (k % 8)) & 1 != 0))
    })
}

/// `Some(true)` while the pointer is over the game's window and the cursor
/// there has a visible pixel; `Some(false)` otherwise; `None` with no X
/// display (or no XFixes) to ask.
pub fn shown() -> Option<bool> {
    CONN.with(|conn| {
        let c = conn.as_ref()?;
        if !pointer_over_game(c) {
            return Some(false);
        }
        Some(cursor_visible(c))
    })
}

/// The window the window manager calls active (`_NET_ACTIVE_WINDOW` on the
/// root window, EWMH): `Some(None)` when none is (the desktop, or all
/// minimised), `Some(Some(game, pid, title))` otherwise, `game` when it is
/// the game's (by class or process, as `shown` tells it). `None` with no X
/// display, or a window manager that doesn't say.
pub fn active_window() -> Option<Option<(bool, u32, String)>> {
    CONN.with(|conn| {
        let c = conn.as_ref()?;
        if c.active_atom == 0 {
            return None;
        }
        let window = unsafe {
            let root = (c.x.XDefaultRootWindow)(c.display);
            let (mut actual_type, mut actual_format) = (0, 0);
            let (mut items, mut after): (c_ulong, c_ulong) = (0, 0);
            let mut data: *mut c_uchar = std::ptr::null_mut();
            let status = (c.x.XGetWindowProperty)(
                c.display,
                root,
                c.active_atom,
                0,
                1,
                xlib::False,
                xlib::XA_WINDOW,
                &mut actual_type,
                &mut actual_format,
                &mut items,
                &mut after,
                &mut data,
            );
            if status != 0 || data.is_null() {
                // No property at all: the window manager doesn't keep it.
                return None;
            }
            let window = (actual_format == 32 && items >= 1).then(|| *(data as *const c_ulong) as xlib::Window);
            (c.x.XFree)(data.cast());
            window?
        };
        if window == 0 {
            return Some(None);
        }
        let title = unsafe {
            let mut name: *mut std::os::raw::c_char = std::ptr::null_mut();
            if (c.x.XFetchName)(c.display, window, &mut name) != 0 && !name.is_null() {
                let s = CStr::from_ptr(name).to_string_lossy().into_owned();
                (c.x.XFree)(name.cast());
                s
            } else {
                String::new()
            }
        };
        let pid = pid_of(c, window).unwrap_or(0);
        Some(Some((is_game_window(c, window), pid, title)))
    })
}

fn cursor_visible(c: &Conn) -> bool {
    unsafe {
        let image = (c.fixes.XFixesGetCursorImage)(c.display);
        if image.is_null() {
            return false;
        }
        let img = &*image;
        let count = img.width as usize * img.height as usize;
        // ARGB, one pixel in the low 32 bits of each c_ulong.
        let visible = !img.pixels.is_null()
            && std::slice::from_raw_parts(img.pixels, count).iter().any(|p| (p >> 24) & 0xff != 0);
        (c.x.XFree)(image.cast());
        visible
    }
}

/// Whether the pointer is over the game's window: the window under it, and
/// each one under that in turn (a frame, then the client), checked by class
/// and process. Ten levels at most.
fn pointer_over_game(c: &Conn) -> bool {
    unsafe {
        let mut window = (c.x.XDefaultRootWindow)(c.display);
        for _ in 0..10 {
            let (mut root, mut child) = (0, 0);
            let (mut rx, mut ry, mut wx, mut wy, mut mask) = (0, 0, 0, 0, 0);
            let ok = (c.x.XQueryPointer)(
                c.display, window, &mut root, &mut child, &mut rx, &mut ry, &mut wx, &mut wy, &mut mask,
            );
            if ok == 0 || child == 0 {
                return false;
            }
            if is_game_window(c, child) {
                return true;
            }
            window = child;
        }
        false
    }
}

fn is_game_window(c: &Conn, window: xlib::Window) -> bool {
    if class_is_game(c, window) {
        return true;
    }
    match pid_of(c, window) {
        Some(pid) if pid != std::process::id() => {
            let dir = std::path::PathBuf::from(format!("/proc/{pid}"));
            let comm = std::fs::read_to_string(dir.join("comm")).unwrap_or_default();
            let cmdline = std::fs::read(dir.join("cmdline")).unwrap_or_default();
            crate::platform::procfs::is_aion2_process(&comm, &cmdline)
        }
        _ => false,
    }
}

/// Wine names a window's class after the program: `aion2.exe`.
fn class_is_game(c: &Conn, window: xlib::Window) -> bool {
    unsafe {
        let mut hint = xlib::XClassHint { res_name: std::ptr::null_mut(), res_class: std::ptr::null_mut() };
        if (c.x.XGetClassHint)(c.display, window, &mut hint) == 0 {
            return false;
        }
        let read = |p: *mut std::os::raw::c_char| {
            if p.is_null() {
                return String::new();
            }
            let s = CStr::from_ptr(p).to_string_lossy().into_owned();
            (c.x.XFree)(p.cast());
            s
        };
        let (name, class) = (read(hint.res_name), read(hint.res_class));
        name.eq_ignore_ascii_case("aion2.exe") || class.eq_ignore_ascii_case("aion2.exe")
    }
}

fn pid_of(c: &Conn, window: xlib::Window) -> Option<u32> {
    if c.pid_atom == 0 {
        return None;
    }
    unsafe {
        let (mut actual_type, mut actual_format) = (0, 0);
        let (mut items, mut after): (c_ulong, c_ulong) = (0, 0);
        let mut data: *mut c_uchar = std::ptr::null_mut();
        let status = (c.x.XGetWindowProperty)(
            c.display,
            window,
            c.pid_atom,
            0,
            1,
            xlib::False,
            xlib::XA_CARDINAL,
            &mut actual_type,
            &mut actual_format,
            &mut items,
            &mut after,
            &mut data,
        );
        if status != 0 || data.is_null() {
            return None;
        }
        // Format 32 comes back as a c_ulong per item.
        let pid = (actual_format == 32 && items >= 1).then(|| *(data as *const c_ulong) as u32);
        (c.x.XFree)(data.cast());
        pid.filter(|&p| p > 0)
    }
}
