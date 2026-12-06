//! The in-game phone's web apps (ported from ReVIctory's `phone_yt`, GPL-3.0):
//! a YouTube and a DuckDuckGo tile on the phone's home screen, opening real
//! mobile pages hosted by Windows' Edge WebView2 runtime.

mod detour;
mod hooks;
mod icon;
mod tv;
mod webview;

/// Starts the in-game TV's channel thread (the TV mod).
pub fn start_tv() {
    tv::start();
}

/// Patches the title's phone functions and starts the (lazy) WebView2 thread.
///
/// # Safety
/// `base` must be the mapped title image of the supported build, before it runs.
pub unsafe fn install(base: usize, size: usize) {
    use crate::phone_screen;
    // SAFETY: as the caller's.
    if let Err(e) = unsafe { hooks::prologues_intact(base, size) } {
        phone_screen::diag_log(&format!("not installed: {e:#}"));
        return;
    }
    // SAFETY: every prologue checked; the title has not started.
    match unsafe { hooks::install(base) } {
        Ok(()) => {
            phone_screen::set_feature_enabled(true);
            webview::start_background_thread();
            #[cfg(feature = "tv")]
            tv::start();
            phone_screen::diag_log("phone hooks installed, WebView2 thread started");
        }
        Err(e) => phone_screen::diag_log(&format!("hooks::install FAILED: {e:#}")),
    }
}
