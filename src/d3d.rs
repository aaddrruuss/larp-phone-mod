//! The host D3D12 side: the device larp makes (through `larp.exe`'s import of
//! `D3D12CreateDevice`), and the command lists' `Barrier` / `ResourceBarrier`.
//!
//! When the phone screen's render target leaves the render-target layout (the
//! title has finished drawing the phone's UI into it, and is about to sample
//! it on the 3D phone), the web frame is copied into it first:
//! render target -> copy destination, the copy, back to render target, then
//! the list's own barrier. The layout is the one the barrier names, so it is
//! exact whatever larp tracks.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

use crate::phone_screen::{self, diag_log};

struct Device(ID3D12Device);
// SAFETY: D3D12 devices are free-threaded.
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

static DEVICE: OnceLock<Device> = OnceLock::new();
static REAL_CREATE: AtomicUsize = AtomicUsize::new(0);
static REAL_CREATE_LIST: AtomicUsize = AtomicUsize::new(0);
static REAL_CREATE_LIST1: AtomicUsize = AtomicUsize::new(0);

/// A command list method table we patched, with the entries it had.
struct Hooked {
    table: AtomicUsize,
    barrier: AtomicUsize,
    resource_barrier: AtomicUsize,
}

/// Lists can each have their own table (a layer in between): an open
/// addressing set of tables, looked up without a lock.
const MAX_TABLES: usize = 16384;
static TABLES: [Hooked; MAX_TABLES] = [const {
    Hooked { table: AtomicUsize::new(0), barrier: AtomicUsize::new(0), resource_barrier: AtomicUsize::new(0) }
}; MAX_TABLES];
static TABLE_COUNT: AtomicUsize = AtomicUsize::new(0);

fn bucket(table: usize) -> usize {
    (table >> 3).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 50 & (MAX_TABLES - 1)
}

/// The slot holding `table`, or the empty slot where it would go.
fn find(table: usize) -> Option<&'static Hooked> {
    let mut i = bucket(table);
    for _ in 0..MAX_TABLES {
        let at = TABLES[i].table.load(Ordering::Acquire);
        if at == table || at == 0 {
            return Some(&TABLES[i]);
        }
        i = (i + 1) & (MAX_TABLES - 1);
    }
    None
}
static PATCHING: std::sync::Mutex<()> = std::sync::Mutex::new(());

type CreateDevice = unsafe extern "system" fn(*mut c_void, D3D_FEATURE_LEVEL, *const GUID, *mut *mut c_void) -> HRESULT;
type BarrierFn = unsafe extern "system" fn(*mut c_void, u32, *const D3D12_BARRIER_GROUP);
type ResourceBarrierFn = unsafe extern "system" fn(*mut c_void, u32, *const D3D12_RESOURCE_BARRIER);
type CreateListFn = unsafe extern "system" fn(
    *mut c_void,
    u32,
    D3D12_COMMAND_LIST_TYPE,
    *mut c_void,
    *mut c_void,
    *const GUID,
    *mut *mut c_void,
) -> HRESULT;
type CreateList1Fn = unsafe extern "system" fn(
    *mut c_void,
    u32,
    D3D12_COMMAND_LIST_TYPE,
    D3D12_COMMAND_LIST_FLAGS,
    *const GUID,
    *mut *mut c_void,
) -> HRESULT;

/// The entries `list`'s table had before ours: (`Barrier`, `ResourceBarrier`).
fn reals(list: *mut c_void) -> (usize, usize) {
    // SAFETY: a COM object's first word is its method table.
    let table = unsafe { *(list as *const usize) };
    find(table)
        .filter(|h| h.table.load(Ordering::Acquire) == table)
        .map_or((0, 0), |h| (h.barrier.load(Ordering::Acquire), h.resource_barrier.load(Ordering::Acquire)))
}

/// Points `larp.exe`'s `D3D12CreateDevice` at ours.
pub unsafe fn hook_device_creation() {
    // SAFETY: the same signature as the import.
    match unsafe { crate::iat::patch("d3d12.dll", "D3D12CreateDevice", create_device as *const () as usize) } {
        Some(crate::iat::Was::Function(real)) => REAL_CREATE.store(real, Ordering::Release),
        // Delay-loaded (larp v1.2.4+): the real export is looked up at the
        // first call, once larp has chosen its Agility SDK version; loading
        // d3d12.dll here, before that, would load the wrong runtime.
        Some(crate::iat::Was::Delayed) => diag_log("D3D12CreateDevice is delay-loaded: resolved at its first call"),
        None => diag_log("larp.exe imports no D3D12CreateDevice: the phone screen is not drawn"),
    }
}

unsafe extern "system" fn create_device(
    adapter: *mut c_void,
    level: D3D_FEATURE_LEVEL,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    let mut real = REAL_CREATE.load(Ordering::Acquire);
    if real == 0 {
        // A delay-loaded import: larp is creating its device, so its runtime
        // choice is made; d3d12.dll is loaded as the delay-load stub would.
        match crate::iat::resolve("d3d12.dll", "D3D12CreateDevice") {
            Some(f) => {
                REAL_CREATE.store(f, Ordering::Release);
                real = f;
            }
            None => return windows::Win32::Foundation::E_FAIL,
        }
    }
    // SAFETY: the real export.
    let real: CreateDevice = unsafe { std::mem::transmute(real) };
    // SAFETY: the caller's arguments, unchanged.
    let hr = unsafe { real(adapter, level, riid, out) };
    if hr.is_ok() && !out.is_null() && DEVICE.get().is_none() {
        // SAFETY: on success `*out` is an interface of the device.
        if let Some(unknown) = unsafe { IUnknown::from_raw_borrowed(&*out) }
            && let Ok(device) = unknown.cast::<ID3D12Device>()
        {
            let _ = DEVICE.set(Device(device.clone()));
            // SAFETY: a live device.
            unsafe {
                patch_device(&device);
                patch_lists(&device);
            }
        }
    }
    hr
}

/// Replaces the device's `CreateCommandList` and `CreateCommandList1`, so
/// every list larp makes has its method table patched, whatever its class.
unsafe fn patch_device(device: &ID3D12Device) {
    // SAFETY: a COM object's first word is its method table; the entries are
    // replaced in place, each kept first.
    unsafe {
        let table = *(device.as_raw() as *const usize);
        let mut old = 0;
        if VirtualProtect(table as *const c_void, size_of::<ID3D12Device_Vtbl>(), PAGE_READWRITE, &mut old) != 0 {
            let d0 = &mut *(table as *mut ID3D12Device_Vtbl);
            REAL_CREATE_LIST.store(d0.CreateCommandList as usize, Ordering::Release);
            d0.CreateCommandList = create_list;
            VirtualProtect(table as *const c_void, size_of::<ID3D12Device_Vtbl>(), old, &mut old);
        } else {
            diag_log("device method table not writable (CreateCommandList)");
        }
        if let Ok(d4) = device.cast::<ID3D12Device4>() {
            let table4 = *(d4.as_raw() as *const usize);
            if VirtualProtect(table4 as *const c_void, size_of::<ID3D12Device4_Vtbl>(), PAGE_READWRITE, &mut old) != 0 {
                let t = &mut *(table4 as *mut ID3D12Device4_Vtbl);
                REAL_CREATE_LIST1.store(t.CreateCommandList1 as usize, Ordering::Release);
                t.CreateCommandList1 = create_list1;
                VirtualProtect(table4 as *const c_void, size_of::<ID3D12Device4_Vtbl>(), old, &mut old);
            }
            diag_log(&format!("device {table:#x} / {table4:#x}: list creation hooked"));
        }
    }
}

/// Patches the method table of the list in `*out`, if new.
unsafe fn adopt(out: *mut *mut c_void, how: &str) {
    if out.is_null() {
        return;
    }
    // SAFETY: on success `*out` is an interface of the new list.
    if let Some(unknown) = unsafe { IUnknown::from_raw_borrowed(&*out) }
        && let Ok(list) = unknown.cast::<ID3D12GraphicsCommandList>()
    {
        // SAFETY: a live list.
        unsafe { patch_table(&list, how) };
    }
}

unsafe extern "system" fn create_list(
    device: *mut c_void,
    node: u32,
    kind: D3D12_COMMAND_LIST_TYPE,
    allocator: *mut c_void,
    state: *mut c_void,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: the entry ours replaced, with the caller's arguments.
    let real: CreateListFn = unsafe { std::mem::transmute(REAL_CREATE_LIST.load(Ordering::Acquire)) };
    let hr = unsafe { real(device, node, kind, allocator, state, riid, out) };
    if hr.is_ok() {
        unsafe { adopt(out, "CreateCommandList") };
    }
    hr
}

unsafe extern "system" fn create_list1(
    device: *mut c_void,
    node: u32,
    kind: D3D12_COMMAND_LIST_TYPE,
    flags: D3D12_COMMAND_LIST_FLAGS,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: the entry ours replaced, with the caller's arguments.
    let real: CreateList1Fn = unsafe { std::mem::transmute(REAL_CREATE_LIST1.load(Ordering::Acquire)) };
    let hr = unsafe { real(device, node, kind, flags, riid, out) };
    if hr.is_ok() {
        unsafe { adopt(out, "CreateCommandList1") };
    }
    hr
}

/// Our own list, made at once, for the table a plain list has.
unsafe fn patch_lists(device: &ID3D12Device) {
    // SAFETY: a live device; the list is ours (made through our hook, which
    // patches its table).
    let made = unsafe {
        device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT).and_then(|allocator| {
            device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
        })
    };
    if let Err(e) = made {
        diag_log(&format!("no command list made: {e}"));
    }
}

/// Replaces `Barrier` and `ResourceBarrier` in `list`'s method table (shared
/// by every list of its class), keeping what was there; once a table.
unsafe fn patch_table(list: &ID3D12GraphicsCommandList, how: &str) {
    // SAFETY: a COM object's first word is its method table.
    let table = unsafe { *(list.as_raw() as *const usize) };
    if find(table).is_some_and(|h| h.table.load(Ordering::Acquire) == table) {
        return;
    }
    let _one = PATCHING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(slot) = find(table) else { return };
    if slot.table.load(Ordering::Acquire) == table {
        return;
    }
    let n = TABLE_COUNT.load(Ordering::Acquire);
    if n >= MAX_TABLES / 2 {
        return;
    }
    // The newest interface must be the same object (one table), or the
    // entries past the first interface are not in this table.
    let has_barrier = list.cast::<ID3D12GraphicsCommandList7>().is_ok_and(|l| l.as_raw() == list.as_raw());
    let size = if has_barrier {
        size_of::<ID3D12GraphicsCommandList7_Vtbl>()
    } else {
        size_of::<ID3D12GraphicsCommandList_Vtbl>()
    };
    let mut old = 0;
    // SAFETY: the table's own pages, made writable for the two entries.
    unsafe {
        if VirtualProtect(table as *const c_void, size, PAGE_READWRITE, &mut old) == 0 {
            diag_log(&format!("list table {table:#x} not writable ({how})"));
            return;
        }
        let l0 = &mut *(table as *mut ID3D12GraphicsCommandList_Vtbl);
        slot.resource_barrier.store(l0.ResourceBarrier as usize, Ordering::Release);
        if has_barrier {
            let l7 = &*(table as *const ID3D12GraphicsCommandList7_Vtbl);
            slot.barrier.store(l7.Barrier as usize, Ordering::Release);
        }
        slot.table.store(table, Ordering::Release);
        TABLE_COUNT.store(n + 1, Ordering::Release);
        l0.ResourceBarrier = resource_barrier;
        if has_barrier {
            let l7 = &mut *(table as *mut ID3D12GraphicsCommandList7_Vtbl);
            l7.Barrier = barrier;
        }
        VirtualProtect(table as *const c_void, size, old, &mut old);
    }
    if n < 4 || n.is_power_of_two() {
        diag_log(&format!("list table #{n} {table:#x} hooked from {how} (enhanced barriers: {has_barrier})"));
    }
}

// --- Texture scan (Ctrl+F12): which textures the frames use, for the TV ---

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;

/// Until when (ms since start) a scan records; 0: none running.
static SCAN_UNTIL: AtomicU64 = AtomicU64::new(0);
static SCAN_NUMBER: AtomicUsize = AtomicUsize::new(0);
/// (width, height, format, flags, layout before, layout after) -> times seen.
static SCAN: Mutex<Option<HashMap<(u64, u32, i32, u32, i32, i32), u32>>> = Mutex::new(None);

fn now_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Until when every game UI event is logged (20 s from each Ctrl+F12).
static UI_LOG_UNTIL: AtomicU64 = AtomicU64::new(0);

pub fn ui_logging() -> bool {
    now_ms() < UI_LOG_UNTIL.load(Ordering::Relaxed)
}

fn scanning() -> bool {
    let until = SCAN_UNTIL.load(Ordering::Relaxed);
    until != 0 && now_ms() < until
}

/// Starts a 3-second scan; its list goes to the log when it ends.
pub fn start_scan() {
    UI_LOG_UNTIL.store(now_ms() + 20_000, Ordering::Relaxed);
    phone_screen::diag_log("UI LOG: every game UI event for 20 s");
    if SCAN_UNTIL.load(Ordering::Relaxed) != 0 {
        return;
    }
    *SCAN.lock().unwrap_or_else(|e| e.into_inner()) = Some(HashMap::new());
    let n = SCAN_NUMBER.fetch_add(1, Ordering::Relaxed) + 1;
    diag_log(&format!("SCAN #{n}: recording 3 s of textures..."));
    SCAN_UNTIL.store(now_ms() + 3000, Ordering::Relaxed);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(3300));
        SCAN_UNTIL.store(0, Ordering::Relaxed);
        let Some(map) = SCAN.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        let mut rows: Vec<_> = map.into_iter().collect();
        rows.sort_by(|a, b| (b.0.0 * b.0.1 as u64).cmp(&(a.0.0 * a.0.1 as u64)).then(a.0.cmp(&b.0)));
        diag_log(&format!("SCAN #{n}: {} kinds of texture", rows.len()));
        for ((w, h, fmt, flags, before, after), count) in rows {
            diag_log(&format!("SCAN #{n} | {w}x{h} fmt={fmt} flags={flags:#x} {before}->{after} x{count}"));
        }
        diag_log(&format!("SCAN #{n}: end"));
    });
}

fn scan_note(texture: &ID3D12Resource, before: i32, after: i32) {
    // SAFETY: a live resource of the barrier.
    let d = unsafe { texture.GetDesc() };
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || d.Width < 64 || d.Height < 64 {
        return;
    }
    let key = (d.Width, d.Height, d.Format.0, d.Flags.0 as u32, before, after);
    if let Some(map) = SCAN.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        && map.len() < 4000
    {
        *map.entry(key).or_insert(0) += 1;
    }
}

/// While a web app is open: every distinct portrait texture (or any target)
/// that a barrier names, with its layouts, logged once each (to find the
/// phone screen's target and how larp lays it out).
fn note_barrier(texture: &ID3D12Resource, before: i32, after: i32, kind: &str) {
    use std::sync::Mutex;
    static SEEN: Mutex<Vec<(u64, u32, i32, i32, i32, u32)>> = Mutex::new(Vec::new());
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let n = CALLS.fetch_add(1, Ordering::Relaxed);
    if n == 0 || n == 1000 || n == 100_000 {
        diag_log(&format!("{kind}: {n} textures in barriers while an app is open"));
    }
    // SAFETY: a live resource of the barrier.
    let d = unsafe { texture.GetDesc() };
    let rt = d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 != 0;
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || !(rt || d.Height as u64 > d.Width) {
        return;
    }
    let key = (d.Width, d.Height, d.Format.0, before, after, d.Flags.0 as u32);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 200 && !seen.contains(&key) {
        seen.push(key);
        diag_log(&format!(
            "{kind} texture {}x{} fmt={} mips={} array={} flags={:#x} {before}->{after} phone={}",
            d.Width,
            d.Height,
            d.Format.0,
            d.MipLevels,
            d.DepthOrArraySize,
            d.Flags.0,
            phone_screen::is_phone_target(&d)
        ));
    }
}

/// The texture of a barrier, borrowed.
fn borrowed(resource: &ManuallyDrop<Option<ID3D12Resource>>) -> Option<&ID3D12Resource> {
    resource.as_ref()
}

unsafe extern "system" fn barrier(list: *mut c_void, count: u32, groups: *const D3D12_BARRIER_GROUP) {
    let scan = scanning();
    let filling = phone_screen::is_youtube_open() || crate::tv_screen::on();
    if (scan || filling) && !groups.is_null() {
        // SAFETY: the caller's groups, `count` of them, each with its barriers.
        for group in unsafe { std::slice::from_raw_parts(groups, count as usize) } {
            if group.Type != D3D12_BARRIER_TYPE_TEXTURE || group.NumBarriers == 0 {
                continue;
            }
            // SAFETY: a texture group's array.
            let textures = unsafe { std::slice::from_raw_parts(group.Anonymous.pTextureBarriers, group.NumBarriers as usize) };
            for t in textures {
                if let Some(texture) = borrowed(&t.pResource) {
                    if scan {
                        scan_note(texture, t.LayoutBefore.0, t.LayoutAfter.0);
                    }
                    if phone_screen::is_youtube_open() {
                        note_barrier(texture, t.LayoutBefore.0, t.LayoutAfter.0, "Barrier");
                    }
                }
                let first = t.Subresources.IndexOrFirstMipLevel;
                let mip0 = first == u32::MAX || (first == 0 && t.Subresources.FirstArraySlice == 0);
                if filling
                    && t.LayoutBefore == D3D12_BARRIER_LAYOUT_RENDER_TARGET
                    && mip0
                    && let Some(texture) = borrowed(&t.pResource)
                {
                    // SAFETY: an open list; the texture in the render-target layout.
                    unsafe { fill(list, texture, true) };
                }
            }
        }
    }
    // SAFETY: the real entry, saved when it was replaced.
    let real: BarrierFn = unsafe { std::mem::transmute(reals(list).0) };
    unsafe { real(list, count, groups) }
}

unsafe extern "system" fn resource_barrier(list: *mut c_void, count: u32, barriers: *const D3D12_RESOURCE_BARRIER) {
    let scan = scanning();
    let filling = phone_screen::is_youtube_open() || crate::tv_screen::on();
    if (scan || filling) && !barriers.is_null() {
        // SAFETY: the caller's barriers, `count` of them.
        for b in unsafe { std::slice::from_raw_parts(barriers, count as usize) } {
            if b.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION {
                continue;
            }
            // SAFETY: a transition's member.
            let t = unsafe { &b.Anonymous.Transition };
            if let Some(texture) = borrowed(&t.pResource) {
                if scan {
                    scan_note(texture, 1000 + t.StateBefore.0, 1000 + t.StateAfter.0);
                }
                if phone_screen::is_youtube_open() {
                    note_barrier(texture, t.StateBefore.0, t.StateAfter.0, "ResourceBarrier");
                }
            }
            let sub = t.Subresource;
            if filling
                && t.StateBefore == D3D12_RESOURCE_STATE_RENDER_TARGET
                && (sub == 0 || sub == D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES)
                && let Some(texture) = borrowed(&t.pResource)
            {
                // SAFETY: an open list; the texture in the render-target state.
                unsafe { fill(list, texture, false) };
            }
        }
    }
    // SAFETY: the real entry, saved when it was replaced.
    let real: ResourceBarrierFn = unsafe { std::mem::transmute(reals(list).1) };
    unsafe { real(list, count, barriers) }
}

/// Copies the web frame into `texture` when it is the phone screen: from the
/// render-target layout (or state) and back to it.
unsafe fn fill(list: *mut c_void, texture: &ID3D12Resource, enhanced: bool) {
    // SAFETY: a live resource of the barrier.
    let desc = unsafe { texture.GetDesc() };
    let phone = phone_screen::is_youtube_open() && phone_screen::is_phone_target(&desc);
    let tv = !phone && crate::tv_screen::on() && crate::tv_screen::is_tv_target(&desc);
    if !phone && !tv {
        return;
    }
    let Some(device) = DEVICE.get() else { return };
    // SAFETY: the caller's list pointer, a live list.
    let Some(gl) = (unsafe { ID3D12GraphicsCommandList::from_raw_borrowed(&list) }) else { return };
    // SAFETY: a live list.
    if unsafe { gl.GetType() } != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return;
    }
    let made = if phone {
        phone_screen::current_upload(&device.0, &desc)
    } else {
        crate::tv_screen::upload(&device.0, &desc)
    };
    let Some((upload, footprint)) = made else { return };
    // (Copies of the interface pointers that are not counted: the locations
    // and barriers only borrow them for the calls below.)
    // SAFETY: as said; the `ManuallyDrop`s are never dropped.
    let (dst_ptr, src_ptr) = unsafe {
        (
            ManuallyDrop::new(Some(std::mem::transmute_copy::<ID3D12Resource, ID3D12Resource>(texture))),
            ManuallyDrop::new(Some(std::mem::transmute_copy::<ID3D12Resource, ID3D12Resource>(&upload))),
        )
    };
    let dst = D3D12_TEXTURE_COPY_LOCATION {
        pResource: dst_ptr,
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let src = D3D12_TEXTURE_COPY_LOCATION {
        pResource: src_ptr,
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
    };
    if enhanced {
        let sub = D3D12_BARRIER_SUBRESOURCE_RANGE {
            IndexOrFirstMipLevel: 0,
            NumMipLevels: 1,
            FirstArraySlice: 0,
            NumArraySlices: 1,
            FirstPlane: 0,
            NumPlanes: 1,
        };
        let step = |sync: [D3D12_BARRIER_SYNC; 2], access: [D3D12_BARRIER_ACCESS; 2], layout: [D3D12_BARRIER_LAYOUT; 2]| {
            D3D12_TEXTURE_BARRIER {
                SyncBefore: sync[0],
                SyncAfter: sync[1],
                AccessBefore: access[0],
                AccessAfter: access[1],
                LayoutBefore: layout[0],
                LayoutAfter: layout[1],
                // SAFETY: as above, not counted, never dropped.
                pResource: ManuallyDrop::new(Some(unsafe { std::mem::transmute_copy(texture) })),
                Subresources: sub,
                Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
            }
        };
        let to_copy = step(
            [D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_SYNC_COPY],
            [D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_ACCESS_COPY_DEST],
            [D3D12_BARRIER_LAYOUT_RENDER_TARGET, D3D12_BARRIER_LAYOUT_COPY_DEST],
        );
        let back = step(
            [D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_SYNC_RENDER_TARGET],
            [D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_ACCESS_RENDER_TARGET],
            [D3D12_BARRIER_LAYOUT_COPY_DEST, D3D12_BARRIER_LAYOUT_RENDER_TARGET],
        );
        let group = |t: &D3D12_TEXTURE_BARRIER| D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: t },
        };
        let real: BarrierFn = unsafe { std::mem::transmute(reals(list).0) };
        // SAFETY: an open direct list; our barriers name the texture's
        // layout as the caller's barrier does; the upload buffer is live
        // (kept in the ring for frames after this one).
        unsafe {
            real(list, 1, &group(&to_copy));
            gl.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            real(list, 1, &group(&back));
        }
    } else {
        let transition = |before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES| D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: as above, not counted, never dropped.
                    pResource: ManuallyDrop::new(Some(unsafe { std::mem::transmute_copy(texture) })),
                    Subresource: 0,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        };
        let to_copy = transition(D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST);
        let back = transition(D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET);
        let real: ResourceBarrierFn = unsafe { std::mem::transmute(reals(list).1) };
        // SAFETY: as above, in the legacy states.
        unsafe {
            real(list, 1, &to_copy);
            gl.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            real(list, 1, &back);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

    /// The tests share the process-wide device hook and screen state: one at a time.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The whole path on WARP (no GPU): device through our hook, a phone-sized
    /// render target cleared to black, the list's barrier out of the render
    /// target layout, then the texture read back: the web frame must be there.
    #[test]
    fn barrier_out_of_render_target_fills_the_phone_screen() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let d3d12 = windows_sys::Win32::System::LibraryLoader::LoadLibraryW(crate::wide("d3d12.dll").as_ptr());
            let real = windows_sys::Win32::System::LibraryLoader::GetProcAddress(d3d12, c"D3D12CreateDevice".as_ptr().cast()).unwrap();
            REAL_CREATE.store(real as usize, Ordering::Release);
            let factory: IDXGIFactory4 = CreateDXGIFactory1().unwrap();
            let warp: IDXGIAdapter = factory.EnumWarpAdapter().unwrap();
            let mut out = std::ptr::null_mut();
            assert!(create_device(warp.as_raw(), D3D_FEATURE_LEVEL_11_0, &ID3D12Device::IID, &mut out).is_ok());
            let device = ID3D12Device::from_raw(out);
            assert!(TABLE_COUNT.load(Ordering::Acquire) > 0, "lists not hooked");
            let enhanced = TABLES.iter().any(|h| h.barrier.load(Ordering::Acquire) != 0);
            println!("WARP: enhanced barriers {enhanced}");

            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap();
            phone_screen::open_app(phone_screen::PhoneApp::YouTube);
            // A red web frame (BGRA), sent once the app is open.
            phone_screen::submit_frame(2, 2, &[0x10, 0x20, 0xF0, 0xFF].repeat(4));
            // Past the opening splash, so the frame itself is drawn.
            std::thread::sleep(std::time::Duration::from_millis(900));

            for use_enhanced in [false, true] {
                if use_enhanced && !enhanced {
                    continue;
                }
                let (w, h) = (864u32, 1536u32);
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: w as u64,
                    Height: h,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                    ..Default::default()
                };
                let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                let mut target: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut target)
                    .unwrap();
                let target = target.unwrap();
                let pitch = (w * 4).next_multiple_of(256);
                let read_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
                let buffer_desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: (pitch * h) as u64,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                let mut readback: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(&read_heap, D3D12_HEAP_FLAG_NONE, &buffer_desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut readback)
                    .unwrap();
                let readback = readback.unwrap();
                let rtv_heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() })
                    .unwrap();
                let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
                device.CreateRenderTargetView(&target, None, rtv);

                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                list.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 0.0], None);
                if use_enhanced {
                    let l7: ID3D12GraphicsCommandList7 = list.cast().unwrap();
                    let t = D3D12_TEXTURE_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_RENDER_TARGET,
                        SyncAfter: D3D12_BARRIER_SYNC_COPY,
                        AccessBefore: D3D12_BARRIER_ACCESS_RENDER_TARGET,
                        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                        LayoutBefore: D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                        LayoutAfter: D3D12_BARRIER_LAYOUT_COPY_SOURCE,
                        pResource: ManuallyDrop::new(Some(target.clone())),
                        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                    };
                    let group = D3D12_BARRIER_GROUP {
                        Type: D3D12_BARRIER_TYPE_TEXTURE,
                        NumBarriers: 1,
                        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &t },
                    };
                    l7.Barrier(&[group]);
                    let _ = ManuallyDrop::into_inner(t.pResource);
                } else {
                    let b = D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 {
                            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                                pResource: ManuallyDrop::new(Some(target.clone())),
                                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                StateBefore: D3D12_RESOURCE_STATE_RENDER_TARGET,
                                StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                            }),
                        },
                    };
                    list.ResourceBarrier(&[b.clone()]);
                    let t = ManuallyDrop::into_inner(b.Anonymous.Transition);
                    let _ = ManuallyDrop::into_inner(t.pResource);
                }
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(readback.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: desc.Format, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                        },
                    },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(target.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                let _ = ManuallyDrop::into_inner(dst.pResource);
                let _ = ManuallyDrop::into_inner(src.pResource);
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                let event = CreateEventW(None, false, false, None).unwrap();
                queue.Signal(&fence, 1).unwrap();
                fence.SetEventOnCompletion(1, event).unwrap();
                WaitForSingleObject(event, INFINITE);
                assert!(device.GetDeviceRemovedReason().is_ok(), "device removed");

                let mut mapped = std::ptr::null_mut();
                readback.Map(0, None, Some(&mut mapped)).unwrap();
                let bytes = std::slice::from_raw_parts(mapped as *const u8, (pitch * h) as usize);
                let at = |x: u32, y: u32| &bytes[(y * pitch + x * 4) as usize..][..4];
                let centre = at(w / 2, h / 3);
                println!("enhanced={use_enhanced}: pixel {:?}, corner {:?}", centre, at(2, 2));
                // RGBA target: the frame's red, not the splash.
                assert!(centre[0] > 200 && centre[1] < 60 && centre[2] < 60, "the phone screen does not show the frame");
                readback.Unmap(0, None);
            }
        }
    }

    #[test]
    fn barrier_out_of_render_target_fills_the_tv_screen() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let d3d12 = windows_sys::Win32::System::LibraryLoader::LoadLibraryW(crate::wide("d3d12.dll").as_ptr());
            let real = windows_sys::Win32::System::LibraryLoader::GetProcAddress(d3d12, c"D3D12CreateDevice".as_ptr().cast()).unwrap();
            REAL_CREATE.store(real as usize, Ordering::Release);
            let factory: IDXGIFactory4 = CreateDXGIFactory1().unwrap();
            let warp: IDXGIAdapter = factory.EnumWarpAdapter().unwrap();
            let mut out = std::ptr::null_mut();
            assert!(create_device(warp.as_raw(), D3D_FEATURE_LEVEL_11_0, &ID3D12Device::IID, &mut out).is_ok());
            let device = ID3D12Device::from_raw(out);
            assert!(TABLE_COUNT.load(Ordering::Acquire) > 0, "lists not hooked");
            let enhanced = TABLES.iter().any(|h| h.barrier.load(Ordering::Acquire) != 0);
            println!("WARP: enhanced barriers {enhanced}");

            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap();
            // The TV on (first channel), a green channel frame (BGRA).
            // The mod ships no channels: switch the TV on directly.
            crate::tv_screen::switch_on_for_test();
            crate::tv_screen::submit(2, 2, &[0x20, 0xE0, 0x10, 0xFF].repeat(4));
            // A volume change: its bar shows on the picture.
            crate::tv_screen::step_volume(0);

            for use_enhanced in [false, true] {
                if use_enhanced && !enhanced {
                    continue;
                }
                let (w, h) = (1920u32, 1088u32);
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: w as u64,
                    Height: h,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                    ..Default::default()
                };
                let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                let mut target: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut target)
                    .unwrap();
                let target = target.unwrap();
                let pitch = (w * 4).next_multiple_of(256);
                let read_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
                let buffer_desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: (pitch * h) as u64,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                let mut readback: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(&read_heap, D3D12_HEAP_FLAG_NONE, &buffer_desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut readback)
                    .unwrap();
                let readback = readback.unwrap();
                let rtv_heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() })
                    .unwrap();
                let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
                device.CreateRenderTargetView(&target, None, rtv);

                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                list.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 0.0], None);
                if use_enhanced {
                    let l7: ID3D12GraphicsCommandList7 = list.cast().unwrap();
                    let t = D3D12_TEXTURE_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_RENDER_TARGET,
                        SyncAfter: D3D12_BARRIER_SYNC_COPY,
                        AccessBefore: D3D12_BARRIER_ACCESS_RENDER_TARGET,
                        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                        LayoutBefore: D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                        LayoutAfter: D3D12_BARRIER_LAYOUT_COPY_SOURCE,
                        pResource: ManuallyDrop::new(Some(target.clone())),
                        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                    };
                    let group = D3D12_BARRIER_GROUP {
                        Type: D3D12_BARRIER_TYPE_TEXTURE,
                        NumBarriers: 1,
                        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &t },
                    };
                    l7.Barrier(&[group]);
                    let _ = ManuallyDrop::into_inner(t.pResource);
                } else {
                    let b = D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 {
                            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                                pResource: ManuallyDrop::new(Some(target.clone())),
                                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                StateBefore: D3D12_RESOURCE_STATE_RENDER_TARGET,
                                StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                            }),
                        },
                    };
                    list.ResourceBarrier(&[b.clone()]);
                    let t = ManuallyDrop::into_inner(b.Anonymous.Transition);
                    let _ = ManuallyDrop::into_inner(t.pResource);
                }
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(readback.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: desc.Format, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                        },
                    },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(target.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                let _ = ManuallyDrop::into_inner(dst.pResource);
                let _ = ManuallyDrop::into_inner(src.pResource);
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                let event = CreateEventW(None, false, false, None).unwrap();
                queue.Signal(&fence, 1).unwrap();
                fence.SetEventOnCompletion(1, event).unwrap();
                WaitForSingleObject(event, INFINITE);
                assert!(device.GetDeviceRemovedReason().is_ok(), "device removed");

                let mut mapped = std::ptr::null_mut();
                readback.Map(0, None, Some(&mut mapped)).unwrap();
                let bytes = std::slice::from_raw_parts(mapped as *const u8, (pitch * h) as usize);
                let at = |x: u32, y: u32| &bytes[(y * pitch + x * 4) as usize..][..4];
                let centre = at(w / 2, h / 3);
                println!("TV enhanced={use_enhanced}: pixel {:?}, corner {:?}", centre, at(2, 2));
                // RGBA target: the channel's green.
                assert!(centre[1] > 200 && centre[0] < 60 && centre[2] < 60, "the TV screen does not show the channel");
                let lit = at(500, 915);
                println!("TV bar block: {lit:?}");
                assert_eq!(lit, &[255, 255, 255, 255], "no volume bar");
                readback.Unmap(0, None);
            }
        }
    }
}
