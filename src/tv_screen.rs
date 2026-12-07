//! The in-game TV: the channel chosen (F12 cycles: off, then each channel of
//! `tv-channels.txt`), the newest frame of the TV's WebView2, and its upload
//! into the TV screen's render target.
//!
//! The TV plays a video: its planes (1920x1088 and 960x544, R8) are uploaded
//! and turned into a 1920x1088 RGBA8 sRGB render target once a frame. That
//! target is filled with the channel, as the phone's screen is with the app.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::phone_screen::diag_log;

pub struct Channel {
    pub name: String,
    pub url: String,
}

/// Written when `tv-channels.txt` is missing: how to add channels, and none.
/// The mod ships no channels: each user lists the ones they may watch.
const DEFAULT_CHANNELS: &str = "; Channels for the in-game TV (larp_tv.dll). F12 in game: off, then each in turn.
; Add your own, one per line:  Name = address of a web page with the live player
; Lines starting with ; are ignored. Example (remove the ; to use it):
; My channel = https://example.com/live/
";

/// The channels: `tv-channels.txt` in larp's folder (written with the
/// instructions alone when missing; no channel until the user adds one).
pub fn channels() -> &'static [Channel] {
    static LIST: OnceLock<Vec<Channel>> = OnceLock::new();
    LIST.get_or_init(|| {
        let path = crate::home().join("tv-channels.txt");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|_| {
            let _ = std::fs::write(&path, DEFAULT_CHANNELS.replace('\n', "\r\n"));
            DEFAULT_CHANNELS.to_owned()
        });
        let list: Vec<Channel> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with(';') && !l.starts_with('#'))
            .filter_map(|l| l.split_once('='))
            .map(|(n, u)| Channel { name: n.trim().to_owned(), url: u.trim().to_owned() })
            .filter(|c| c.url.starts_with("https://") || c.url.starts_with("http://"))
            .collect();
        diag_log(&format!("TV: {} channels from {}", list.len(), path.display()));
        if list.is_empty() {
            diag_log("TV: no channel listed; add `Name = https://...` lines to tv-channels.txt");
        }
        list
    })
}

/// 0: off; n: `channels()[n - 1]`.
static CHANNEL: AtomicUsize = AtomicUsize::new(0);

pub fn current() -> usize {
    CHANNEL.load(Ordering::Relaxed)
}

pub fn on() -> bool {
    current() != 0
}

/// Off, then each channel in turn; returns the new one.
pub fn cycle() -> usize {
    let n = channels().len();
    let next = if n == 0 { 0 } else { (current() + 1) % (n + 1) };
    let was = CHANNEL.swap(next, Ordering::Relaxed);
    if was == 0 {
        GAME_TV_LOWERED.store(false, Ordering::Relaxed);
    }
    let name = if next == 0 { "off" } else { channels()[next - 1].name.as_str() };
    diag_log(&format!("TV: channel -> {name}"));
    next
}

/// Channel 1 on, whatever `tv-channels.txt` lists (the tests' TV).
#[cfg(test)]
pub fn switch_on_for_test() {
    CHANNEL.store(1, Ordering::Relaxed);
    GAME_TV_LOWERED.store(false, Ordering::Relaxed);
}

fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// The TV's volume, 0 to 10 (`tv-volume.txt` keeps it between runs).
static VOLUME: AtomicU64 = AtomicU64::new(u64::MAX);
/// When the volume last changed (its bar shows on the TV for a while).
static VOLUME_CHANGED_MS: AtomicU64 = AtomicU64::new(0);
const VOLUME_BAR_MS: u64 = 2000;

pub fn volume() -> u32 {
    let v = VOLUME.load(Ordering::Relaxed);
    if v != u64::MAX {
        return v as u32;
    }
    let read = std::fs::read_to_string(crate::home().join("tv-volume.txt"))
        .ok()
        .and_then(|t| t.trim().parse::<u32>().ok())
        .map_or(5, |v| v.min(10));
    VOLUME.store(read as u64, Ordering::Relaxed);
    read
}

/// One step up (1) or down (-1), kept in `tv-volume.txt`.
pub fn step_volume(step: i32) {
    let v = (volume() as i32 + step).clamp(0, 10) as u32;
    VOLUME.store(v as u64, Ordering::Relaxed);
    VOLUME_CHANGED_MS.store(now_ms().max(1), Ordering::Relaxed);
    let _ = std::fs::write(crate::home().join("tv-volume.txt"), format!("{v}\r\n"));
    diag_log(&format!("TV: volume {v}/10"));
}

/// The volume while its bar is to be shown.
fn volume_bar() -> Option<u32> {
    let at = VOLUME_CHANGED_MS.load(Ordering::Relaxed);
    (at != 0 && now_ms().saturating_sub(at) < VOLUME_BAR_MS).then(volume)
}

/// Whether a channel is on and a TV near (its screen drawn lately): the
/// TV's controls (volume) then act.
pub fn near_and_on() -> bool {
    on() && seen_within(1500)
}

/// Whether the game's own TV sound was turned down since the channel came on.
static GAME_TV_LOWERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True once per channel-on: then the game's TV is to be turned down.
pub fn lower_game_tv_once() -> bool {
    !GAME_TV_LOWERED.swap(true, Ordering::Relaxed)
}

/// When the TV screen was last filled (it is being drawn: a TV is near).
static LAST_FILL_MS: AtomicU64 = AtomicU64::new(0);

/// Whether the TV screen was filled in the last `ms`.
pub fn seen_within(ms: u64) -> bool {
    let at = LAST_FILL_MS.load(Ordering::Relaxed);
    at != 0 && now_ms().saturating_sub(at) < ms
}

struct Frame {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    generation: u64,
}

static FRAME: Mutex<Frame> = Mutex::new(Frame { width: 0, height: 0, bgra: Vec::new(), generation: 0 });

/// A captured top-down BGRA frame of the TV's WebView2.
pub fn submit(width: u32, height: u32, bgra: &[u8]) {
    let len = width as usize * height as usize * 4;
    if width == 0 || height == 0 || bgra.len() < len {
        return;
    }
    let mut f = FRAME.lock().unwrap_or_else(|e| e.into_inner());
    f.width = width;
    f.height = height;
    f.bgra.clear();
    f.bgra.extend_from_slice(&bgra[..len]);
    f.generation += 1;
}

/// Drops the frame (black until the next channel's first frame).
pub fn clear() {
    let mut f = FRAME.lock().unwrap_or_else(|e| e.into_inner());
    f.width = 0;
    f.height = 0;
    f.bgra.clear();
    f.generation += 1;
}

/// The TV screen's render target (`LARP_TV_RT=WxH` for another size).
pub fn is_tv_target(desc: &D3D12_RESOURCE_DESC) -> bool {
    static SIZE: OnceLock<(u64, u32)> = OnceLock::new();
    let size = *SIZE.get_or_init(|| {
        std::env::var("LARP_TV_RT")
            .ok()
            .and_then(|v| {
                let (w, h) = v.trim().split_once(['x', 'X'])?;
                Some((w.parse().ok()?, h.parse().ok()?))
            })
            .unwrap_or((1920, 1088))
    });
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && (desc.Width, desc.Height) == size
        && desc.DepthOrArraySize == 1
        && desc.MipLevels <= 1
        && (desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0) != 0
        && byte_order(desc.Format).is_some()
}

/// The copy format of a target, and whether it is stored red first.
fn byte_order(f: DXGI_FORMAT) -> Option<(DXGI_FORMAT, bool)> {
    match f {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_R8G8B8A8_TYPELESS => {
            Some((DXGI_FORMAT_R8G8B8A8_UNORM, true))
        }
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_TYPELESS => {
            Some((DXGI_FORMAT_B8G8R8A8_UNORM, false))
        }
        _ => None,
    }
}

struct Slot {
    resource: ID3D12Resource,
    mapped: *mut u8,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    pitch: u32,
}

// SAFETY: only used under `UPLOADS`' lock.
unsafe impl Send for Slot {}

const RING: usize = 4;

struct Uploads {
    slots: [Option<Slot>; RING],
    next: usize,
    last: usize,
    generation: u64,
    fills: u64,
    bar: Option<u32>,
}

static UPLOADS: Mutex<Uploads> =
    Mutex::new(Uploads { slots: [const { None }; RING], next: 0, last: 0, generation: u64::MAX, fills: 0, bar: None });

fn new_slot(device: &ID3D12Device, width: u32, height: u32, format: DXGI_FORMAT) -> Option<Slot> {
    let pitch = (width * 4).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: pitch as u64 * height as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: a live device; an upload buffer, mapped for good.
    unsafe {
        device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut resource)
            .ok()?;
        let resource = resource?;
        let mut mapped = std::ptr::null_mut();
        resource.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut mapped)).ok()?;
        Some(Slot { resource, mapped: mapped.cast(), width, height, format, pitch })
    }
}

/// The 16:9 picture (the target's top `width * 9 / 16` rows: 1080 of 1088)
/// scaled from the frame; black where there is none.
fn fill(slot: &Slot, frame: &Frame, red_first: bool, bar: Option<u32>) {
    let (w, h) = (slot.width, slot.height);
    let shown = (w * 9 / 16).min(h).max(1);
    // The volume bar: 10 blocks low in the picture, the volume's lit.
    let (bx, bw, by, bh) = (w / 4, w / 2, shown * 82 / 100, (shown / 18).max(8));
    let block = |x: u32, y: u32| -> Option<[u8; 3]> {
        let level = bar?;
        if x < bx - 12 || x >= bx + bw + 12 || y < by - 12 || y >= by + bh + 12 {
            return None;
        }
        let inside = x >= bx && x < bx + bw && y >= by && y < by + bh;
        if !inside {
            return Some([20, 20, 20]);
        }
        let cell = bw / 10;
        let i = (x - bx) / cell;
        let gap = (x - bx) % cell < 4;
        Some(if gap {
            [20, 20, 20]
        } else if i < level {
            [255, 255, 255]
        } else {
            [70, 70, 70]
        })
    };
    let have = frame.width > 0 && !frame.bgra.is_empty();
    let xs: Vec<usize> = (0..w).map(|x| (x as u64 * frame.width as u64 / w as u64) as usize).collect();
    for y in 0..h {
        // SAFETY: row `y` of the mapped buffer, `pitch` bytes.
        let row = unsafe { std::slice::from_raw_parts_mut(slot.mapped.add(y as usize * slot.pitch as usize), slot.pitch as usize) };
        if !have {
            row[..w as usize * 4].iter_mut().enumerate().for_each(|(i, b)| *b = if i % 4 == 3 { 255 } else { 0 });
            if bar.is_some() {
                for x in 0..w {
                    if let Some([r, g, b]) = block(x, y) {
                        let o = x as usize * 4;
                        row[o..o + 3].copy_from_slice(&[r, g, b]);
                    }
                }
            }
            continue;
        }
        let sy = (y.min(shown - 1) as u64 * frame.height as u64 / shown as u64) as usize;
        let src = &frame.bgra[sy * frame.width as usize * 4..][..frame.width as usize * 4];
        let bar_row = bar.is_some() && y + 12 >= by && y < by + bh + 12;
        for (x, &sx) in xs.iter().enumerate() {
            let o = x * 4;
            if bar_row && let Some([r, g, b]) = block(x as u32, y) {
                // (red first: RGBA; else BGRA)
                let px = if red_first { [r, g, b] } else { [b, g, r] };
                row[o..o + 3].copy_from_slice(&px);
                row[o + 3] = 255;
                continue;
            }
            let p = &src[sx * 4..sx * 4 + 4];
            if red_first {
                row[o] = p[2];
                row[o + 1] = p[1];
                row[o + 2] = p[0];
            } else {
                row[o] = p[0];
                row[o + 1] = p[1];
                row[o + 2] = p[2];
            }
            row[o + 3] = 255;
        }
    }
}

/// The upload buffer with the channel's picture for a target of `desc`
/// (refilled for each new frame), and its footprint.
pub fn upload(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    let (format, red_first) = byte_order(desc.Format)?;
    let (w, h) = (desc.Width as u32, desc.Height);
    LAST_FILL_MS.store(now_ms(), Ordering::Relaxed);
    let mut u = UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
    let frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
    let fits = |s: &Option<Slot>| s.as_ref().is_some_and(|s| s.width == w && s.height == h && s.format == format);
    let bar = volume_bar();
    if u.generation != frame.generation || u.bar != bar || !fits(&u.slots[u.last]) {
        let i = u.next % RING;
        u.next = u.next.wrapping_add(1);
        if !fits(&u.slots[i]) {
            u.slots[i] = Some(new_slot(device, w, h, format)?);
        }
        fill(u.slots[i].as_ref()?, &frame, red_first, bar);
        u.bar = bar;
        u.last = i;
        u.generation = frame.generation;
        u.fills += 1;
        if u.fills == 1 || u.fills == 120 {
            diag_log(&format!("TV: screen {w}x{h} fmt={} filled #{} (frame {}x{})", desc.Format.0, u.fills, frame.width, frame.height));
        }
    }
    let slot = u.slots[u.last].as_ref()?;
    Some((
        slot.resource.clone(),
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: slot.format, Width: w, Height: h, Depth: 1, RowPitch: slot.pitch },
        },
    ))
}
