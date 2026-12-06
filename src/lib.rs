//! `larp_phone_web.dll`: a larp mod (put it in larp's `mods\` folder) that adds
//! YouTube and DuckDuckGo apps to the in-game phone, shown on the phone's 3D
//! screen, like ReVIctory's `VICTORY_PHONE_YOUTUBE`.
//!
//! Nothing of larp's source is changed. The mod only uses what any mod sees:
//!
//! - larp loads it from `mods\` before the title and the D3D12 device exist;
//! - the title image appears as `larp-image-<build hash>.dll` (a loader
//!   notification gives its base before it runs); the build 1.0.2.1 only;
//! - `larp.exe`'s imports of `D3D12CreateDevice` (to learn the device and
//!   patch the command lists' `Barrier` / `ResourceBarrier`) and of
//!   `GetAsyncKeyState` (to keep the keyboard from the title while a web app
//!   has it);
//! - the game window (subclassed for the keyboard and the mouse while a web
//!   app is open);
//! - larp's trainer page (`LARP_TRAINER=1`), for the pad's buttons and to hold
//!   the D-pad, A, B, LB and RB back from the title while a web app is open.
//!
//! Off unless `LARP_PHONE_WEB=1`; `LARP_PHONE_WEB_KEY=F1..F12` is the key
//! that opens and closes YouTube (F11 by default; F7 is larp's first person).
//! Diagnostics: `logs\larp-phone-web.log`.

#![cfg(windows)]
// A build of one of the two mods leaves the other's parts unused.
#![cfg_attr(not(all(feature = "phone", feature = "tv")), allow(dead_code, unused_imports))]
#![allow(clippy::missing_safety_doc)]

mod d3d;
mod iat;
mod input;
mod phone_screen;
mod phone_yt;
mod tv_screen;

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::HINSTANCE;
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;

/// The supported title build's image, as larp names its prepared copy.
const TITLE_IMAGE: &str = "larp-image-b99f876b74d4a77f.dll";

/// larp's folder: `larp.exe`'s, or its parent when that is `bin`.
pub(crate) fn home() -> PathBuf {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let mut buf = vec![0u16; 1024];
        // SAFETY: the process' own module, into a buffer of its length.
        let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
        let exe = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
        let dir = exe.parent().map(PathBuf::from).unwrap_or_default();
        if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("bin")) {
            dir.parent().map(PathBuf::from).unwrap_or(dir)
        } else {
            dir
        }
    })
    .clone()
}

/// The virtual key that toggles YouTube (`LARP_PHONE_WEB_KEY`, F11 by default).
pub(crate) fn toggle_key() -> i32 {
    static KEY: OnceLock<i32> = OnceLock::new();
    *KEY.get_or_init(|| {
        std::env::var("LARP_PHONE_WEB_KEY")
            .ok()
            .and_then(|v| v.trim().to_ascii_uppercase().strip_prefix('F').and_then(|n| n.parse::<i32>().ok()))
            .filter(|n| (1..=12).contains(n) && *n != 7 && *n != 9 && *n != 10)
            .map_or(0x7A, |n| 0x70 + n - 1)
    })
}

/// Off unless `LARP_PHONE_WEB=1` (the launcher's "Phone web apps" switch):
/// the DLL in `mods\` changes nothing by itself.
/// The phone mod starts with `LARP_PHONE_WEB=1` (the launcher sets it); the
/// TV mod unless `LARP_TV=0`.
fn enabled() -> bool {
    if !cfg!(feature = "phone") {
        return !std::env::var("LARP_TV").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"));
    }
    std::env::var("LARP_PHONE_WEB").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

// --- The title image's arrival (ntdll's loader notification) ---

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct LoadedData {
    flags: u32,
    full_name: *const UnicodeString,
    base_name: *const UnicodeString,
    base: *mut c_void,
    size: u32,
}

type Notify = unsafe extern "system" fn(reason: u32, data: *const LoadedData, context: *mut c_void);
type Register = unsafe extern "system" fn(flags: u32, notify: Notify, context: *mut c_void, cookie: *mut *mut c_void) -> i32;

static INSTALLED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_dll(reason: u32, data: *const LoadedData, _context: *mut c_void) {
    const LOADED: u32 = 1;
    if reason != LOADED || data.is_null() {
        return;
    }
    // SAFETY: the loader's data for this notification.
    let (name, base, size) = unsafe {
        let d = &*data;
        if d.base_name.is_null() {
            return;
        }
        let s = &*d.base_name;
        (String::from_utf16_lossy(std::slice::from_raw_parts(s.buffer, s.length as usize / 2)), d.base as usize, d.size as usize)
    };
    if !name.eq_ignore_ascii_case(TITLE_IMAGE) || INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    phone_screen::diag_log(&format!("title image {name} mapped at {base:#x}"));
    // SAFETY: the supported build's image, mapped and not yet run (larp calls
    // its entry itself later).
    unsafe { phone_yt::install(base, size) };
    if phone_screen::feature_enabled() {
        input::start();
    }
}

/// The mod's name (its log is `logs\<name>.log`).
pub(crate) const MOD_NAME: &str = if cfg!(feature = "phone") { "larp-phone-web" } else { "larp-tv" };

fn start() {
    phone_screen::diag_log(&format!("{MOD_NAME} loaded (home {})", home().display()));
    if !cfg!(feature = "phone") {
        // The TV mod: list creation (to fill the TV screen), the pad (volume)
        // and its own thread; nothing of the title is patched.
        unsafe {
            d3d::hook_device_creation();
            input::hook_pad();
        }
        phone_yt::start_tv();
        return;
    }
    // SAFETY: ntdll is always loaded; the export's documented signature.
    let register = unsafe {
        let ntdll = GetModuleHandleW(wide("ntdll.dll").as_ptr());
        GetProcAddress(ntdll, c"LdrRegisterDllNotification".as_ptr().cast())
    };
    let Some(register) = register else {
        phone_screen::diag_log("no LdrRegisterDllNotification: not installed");
        return;
    };
    // SAFETY: as above.
    let register: Register = unsafe { std::mem::transmute(register) };
    let mut cookie = std::ptr::null_mut();
    // SAFETY: a static callback, kept for the process' life.
    let status = unsafe { register(0, on_dll, std::ptr::null_mut(), &mut cookie) };
    if status < 0 {
        phone_screen::diag_log(&format!("LdrRegisterDllNotification failed: {status:#x}"));
        return;
    }
    // SAFETY: patching larp.exe's own import table entries.
    unsafe {
        d3d::hook_device_creation();
        input::hook_keyboard();
        input::hook_pad();
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(_module: HINSTANCE, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == DLL_PROCESS_ATTACH && enabled() {
        start();
    }
    1
}
