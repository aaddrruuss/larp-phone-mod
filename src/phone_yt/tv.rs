//! The in-game TV's channel: a second, landscape WebView2 on its own thread,
//! showing the chosen channel's live page with its video drawn over the
//! whole page, captured for `tv_screen`. F12 (with the game in front, Ctrl
//! not held) cycles off / each channel. The sound plays only while a TV
//! screen is being drawn (one is near).

use std::time::{Duration, Instant};

use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, GetWindowThreadProcessId, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

use super::webview::{CaptureSurface, create_host_window_sized, init_webview2_with};
use crate::phone_screen::diag_log;
use crate::tv_screen;

const TV_W: i32 = 1280;
const TV_H: i32 = 720;
const VK_TV: i32 = 0x7B; // F12

/// In every frame of the page: accept the cookie banner, start the biggest
/// video and draw it over the whole frame (a canvas on top, so the page's
/// layout does not matter); a page with no video of its own puts its biggest
/// frame (the player's iframe) over the whole page instead.
const TV_SCRIPT: &str = r#"(function () {
  if (window.__larpTv) return;
  window.__larpTv = true;
  if (window.__larpMute === undefined) window.__larpMute = false;
  var canvas = null, ctx = null;
  // The mute (sound only near a TV) reaches the player's frames by message.
  window.addEventListener('message', function (e) {
    if (!e.data || e.data.larpMute === undefined) return;
    window.__larpMute = !!e.data.larpMute;
    if (typeof e.data.larpVolume === 'number') window.__larpVolume = e.data.larpVolume;
    apply();
    for (var i = 0; i < frames.length; i++) { try { frames[i].postMessage(e.data, '*'); } catch (x) {} }
  });
  function apply() {
    document.querySelectorAll('video').forEach(function (v) {
      v.muted = !!window.__larpMute;
      if (typeof window.__larpVolume === 'number') { try { v.volume = window.__larpVolume; } catch (x) {} }
    });
  }
  function biggestVideo() {
    var best = null, area = 0;
    document.querySelectorAll('video').forEach(function (v) {
      var a = (v.videoWidth || 0) * (v.videoHeight || 0);
      if (a > area) { area = a; best = v; }
    });
    return best;
  }
  function consent() {
    var b = document.querySelector('#onetrust-accept-btn-handler, #didomi-notice-agree-button, .cmplz-accept, button[id*="accept"], button[class*="accept"]');
    if (!b) {
      var all = document.querySelectorAll('button, a[role=button]');
      for (var i = 0; i < all.length; i++) {
        if (/^\s*(aceptar|acepto|accept|aceptar todo|aceptar y cerrar|consentir)/i.test(all[i].textContent || '')) { b = all[i]; break; }
      }
    }
    if (b) { try { b.click(); } catch (e) {} }
  }
  function startPlayers() {
    var b = document.querySelector('.vjs-big-play-button, .jw-display-icon-display, .plyr__control--overlaid, button[aria-label*="eproduc"], button[title*="eproduc"], button[aria-label*="Play"], .play-button');
    if (b) { try { b.click(); } catch (e) {} }
    document.querySelectorAll('video').forEach(function (v) {
      if (v.paused) { v.muted = true; v.play && v.play().catch(function () {}); }
    });
  }
  function bigFrame() {
    var best = null, area = 0;
    document.querySelectorAll('iframe').forEach(function (f) {
      var r = f.getBoundingClientRect(), a = r.width * r.height;
      if (a > area) { area = a; best = f; }
    });
    return area > 20000 ? best : null;
  }
  function draw() {
    if (canvas) {
      var W = innerWidth, H = innerHeight, v = biggestVideo();
      if (canvas.width !== W) canvas.width = W;
      if (canvas.height !== H) canvas.height = H;
      ctx.fillStyle = '#000';
      ctx.fillRect(0, 0, W, H);
      if (v && v.videoWidth) {
        var s = Math.min(W / v.videoWidth, H / v.videoHeight), w = v.videoWidth * s, h = v.videoHeight * s;
        try { ctx.drawImage(v, (W - w) / 2, (H - h) / 2, w, h); } catch (e) {}
      }
    }
    requestAnimationFrame(draw);
  }
  function tick() {
    consent();
    var v = biggestVideo();
    if (!v || !v.videoWidth) {
      startPlayers();
      var f = window === window.top ? bigFrame() : null;
      if (f && !v) {
        f.style.cssText += ';position:fixed!important;left:0!important;top:0!important;width:100vw!important;height:100vh!important;z-index:2147483647!important;border:0!important;background:#000!important';
        try { f.allow = (f.allow ? f.allow + ';' : '') + 'autoplay'; } catch (e) {}
      }
      return;
    }
    apply();
    if (v.paused) { v.play().catch(function () {}); }
    if (!canvas) {
      canvas = document.createElement('canvas');
      canvas.style.cssText = 'position:fixed;left:0;top:0;width:100vw;height:100vh;z-index:2147483647;background:#000;pointer-events:none';
      (document.body || document.documentElement).appendChild(canvas);
      ctx = canvas.getContext('2d');
      draw();
    }
  }
  setInterval(tick, 700);
})();"#;

fn game_in_front() -> bool {
    let mut pid = 0;
    // SAFETY: plain queries.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
    pid == std::process::id()
}

pub(super) fn start() {
    let spawned = std::thread::Builder::new().name("larp-tv".into()).spawn(run);
    if let Err(e) = spawned {
        diag_log(&format!("TV thread not started: {e}"));
    }
}

fn run() {
    // SAFETY: this thread's own single-threaded apartment for WebView2.
    if unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) } < 0 {
        diag_log("TV: CoInitializeEx failed");
        return;
    }
    let channels = tv_screen::channels();
    let (Some(hwnd), Some(surface)) = (create_host_window_sized(TV_W, TV_H), CaptureSurface::new(TV_W, TV_H)) else {
        diag_log("TV: no host window / capture surface");
        return;
    };
    let mut view = None;
    let mut shown = 0usize;
    let mut key_was_down = false;
    let (mut plus_was_down, mut minus_was_down) = (false, false);
    let mut sent_volume: Option<u32> = None;
    let mut muted: Option<bool> = None;
    let mut last_capture = Instant::now();
    let mut msg = MSG::default();
    diag_log("TV thread running (F12: channel)");
    loop {
        // SAFETY: this thread's message queue (WebView2 needs it pumped).
        unsafe {
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // SAFETY: plain key queries (our own import, not larp's).
        let down = game_in_front()
            && unsafe { GetAsyncKeyState(VK_TV) } < 0
            && unsafe { GetAsyncKeyState(VK_CONTROL.into()) } >= 0;
        if down && !key_was_down {
            tv_screen::cycle();
        }
        key_was_down = down;
        // + / - (main keys or keypad) near a TV with a channel on: volume.
        let plus = game_in_front() && [0xBB, 0x6B].iter().any(|&k| unsafe { GetAsyncKeyState(k) } < 0);
        let minus = game_in_front() && [0xBD, 0x6D].iter().any(|&k| unsafe { GetAsyncKeyState(k) } < 0);
        if tv_screen::near_and_on() {
            if plus && !plus_was_down {
                tv_screen::step_volume(1);
            }
            if minus && !minus_was_down {
                tv_screen::step_volume(-1);
            }
        }
        (plus_was_down, minus_was_down) = (plus, minus);

        let channel = tv_screen::current();
        if channel != shown {
            tv_screen::clear();
            muted = None;
            sent_volume = None;
            if channel == 0 {
                if let Some(v) = &view {
                    // SAFETY: a live WebView2 of this thread.
                    unsafe { super::webview::WebViewHandle::navigate(v, "about:blank") };
                }
            } else if let Some(c) = channels.get(channel - 1) {
                match &view {
                    // SAFETY: as above.
                    Some(v) => unsafe { super::webview::WebViewHandle::navigate(v, &c.url) },
                    None => {
                        // SAFETY: our host window, on this STA thread.
                        view = unsafe { init_webview2_with(hwnd, &c.url, TV_W, TV_H, &[TV_SCRIPT], false) };
                        if view.is_none() {
                            diag_log("TV: WebView2 failed to start");
                        }
                    }
                }
                diag_log(&format!("TV: loading {} ({})", c.name, c.url));
            }
            shown = channel;
        }

        if channel != 0
            && let Some(v) = &view
        {
            if last_capture.elapsed() >= Duration::from_millis(33) {
                last_capture = Instant::now();
                surface.capture_to(hwnd, tv_screen::submit);
                // Sound only while a TV screen is drawn (a TV is near).
                let mute = !tv_screen::seen_within(1500);
                let volume = tv_screen::volume();
                if muted != Some(mute) || sent_volume != Some(volume) {
                    muted = Some(mute);
                    sent_volume = Some(volume);
                    let level = volume as f32 / 10.0;
                    let js = format!("window.postMessage({{ larpMute: {mute}, larpVolume: {level} }}, '*');");
                    // SAFETY: as above.
                    unsafe { v.execute_script(&js) };
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        } else {
            std::thread::sleep(Duration::from_millis(40));
        }
    }
}
