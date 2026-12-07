//! Replacing one entry of `larp.exe`'s import address table: its ordinary
//! imports, or its delay-loaded ones (larp v1.2.4+ delay-loads `d3d12.dll`,
//! so that it can choose the Agility SDK version before Windows loads it).

use std::ffi::{CStr, c_void};

use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

/// What a patched import pointed at before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Was {
    /// An ordinary import: the function itself.
    Function(usize),
    /// A delay-loaded import: its slot pointed at the loader stub, which on
    /// first use loads the DLL and writes the function over the slot (ours
    /// included). The caller resolves the function itself, when first
    /// called, from the DLL by name.
    Delayed,
}

/// An import's slot in the image at `base`, and whether it is delay-loaded.
///
/// # Safety
/// `base` must be a mapped PE32+ image (mapped as an image: RVAs valid).
pub unsafe fn find_slot(base: usize, dll: &str, function: &str) -> Option<(*mut usize, bool)> {
    // SAFETY: every offset read is from the image's own headers.
    unsafe {
        let at = |rva: u32| (base + rva as usize) as *const u8;
        let pe = base + *(at(0x3c) as *const u32) as usize;
        // The data directories start at offset 112 of a PE32+ optional
        // header (at pe + 24): entry 1 the imports, entry 13 the delay ones.
        let dir = |index: usize| *((pe + 24 + 112 + index * 8) as *const u32);
        // Walks one table of names beside its slots.
        let scan = |names_rva: u32, iat_rva: u32| -> Option<*mut usize> {
            let mut names = at(names_rva) as *const u64;
            let mut slot = at(iat_rva) as *mut usize;
            while *names != 0 {
                if *names >> 63 == 0 && CStr::from_ptr(at(*names as u32 + 2).cast()).to_bytes() == function.as_bytes() {
                    return Some(slot);
                }
                names = names.add(1);
                slot = slot.add(1);
            }
            None
        };
        // IMAGE_IMPORT_DESCRIPTOR: OriginalFirstThunk, TimeDateStamp,
        // ForwarderChain, Name, FirstThunk.
        let import_rva = dir(1);
        if import_rva != 0 {
            let mut desc = at(import_rva) as *const [u32; 5];
            while (*desc)[3] != 0 {
                let [names_rva, _, _, name_rva, iat_rva] = *desc;
                if CStr::from_ptr(at(name_rva).cast()).to_string_lossy().eq_ignore_ascii_case(dll)
                    && let Some(slot) = scan(if names_rva != 0 { names_rva } else { iat_rva }, iat_rva)
                {
                    return Some((slot, false));
                }
                desc = desc.add(1);
            }
        }
        // IMAGE_DELAYLOAD_DESCRIPTOR: Attributes, DllNameRVA,
        // ModuleHandleRVA, ImportAddressTableRVA, ImportNameTableRVA,
        // BoundImportAddressTableRVA, UnloadInformationTableRVA, TimeDateStamp.
        // Only the RVA form (attribute bit 0), which every current linker writes.
        let delay_rva = dir(13);
        if delay_rva != 0 {
            let mut desc = at(delay_rva) as *const [u32; 8];
            while (*desc)[1] != 0 {
                let [attributes, name_rva, _, iat_rva, names_rva, ..] = *desc;
                if attributes & 1 == 1
                    && CStr::from_ptr(at(name_rva).cast()).to_string_lossy().eq_ignore_ascii_case(dll)
                    && let Some(slot) = scan(names_rva, iat_rva)
                {
                    return Some((slot, true));
                }
                desc = desc.add(1);
            }
        }
        None
    }
}

/// Points `larp.exe`'s import of `dll!function` at `hook`; returns what it
/// pointed at, or `None` when there is no such import.
///
/// # Safety
/// `hook` must have the imported function's signature.
pub unsafe fn patch(dll: &str, function: &str, hook: usize) -> Option<Was> {
    // SAFETY: the process' main module, a mapped PE image.
    unsafe {
        let base = GetModuleHandleW(std::ptr::null()) as usize;
        let (slot, delayed) = find_slot(base, dll, function)?;
        let mut old = 0;
        if VirtualProtect(slot as *const c_void, 8, PAGE_READWRITE, &mut old) == 0 {
            return None;
        }
        let was = std::ptr::replace(slot, hook);
        VirtualProtect(slot as *const c_void, 8, old, &mut old);
        Some(if delayed { Was::Delayed } else { Was::Function(was) })
    }
}

/// `dll!function`, loading the DLL (by name, the system's search) if it is
/// not loaded yet.
pub fn resolve(dll: &str, function: &str) -> Option<usize> {
    let wide: Vec<u16> = dll.encode_utf16().chain(Some(0)).collect();
    let name = std::ffi::CString::new(function).ok()?;
    // SAFETY: NUL-terminated names.
    unsafe {
        let module = LoadLibraryW(wide.as_ptr());
        if module.is_null() {
            return None;
        }
        GetProcAddress(module, name.as_ptr().cast()).map(|f| f as usize)
    }
}

/// [`patch`], with the function the import named in hand: a delay-loaded
/// import's is [`resolve`]d now (for DLLs that may be loaded early).
///
/// # Safety
/// As [`patch`].
pub unsafe fn patch_now(dll: &str, function: &str, hook: usize) -> Option<usize> {
    // SAFETY: as the caller's.
    match unsafe { patch(dll, function, hook) }? {
        Was::Function(real) => Some(real),
        Was::Delayed => resolve(dll, function),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW};

    /// The import is found in either table of a real `larp.exe` (mapped as
    /// an image, not run): `LARP_EXE` names one; skipped without it.
    #[test]
    fn finds_d3d12_create_device_in_larp_exe() {
        let Some(path) = std::env::var_os("LARP_EXE") else {
            eprintln!("LARP_EXE unset: skipped");
            return;
        };
        let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(Some(0)).collect();
        // SAFETY: a NUL-terminated path; mapped as an image resource, so its
        // RVAs are valid and nothing of it runs.
        unsafe {
            let module = LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_AS_IMAGE_RESOURCE);
            assert!(!module.is_null(), "cannot map {}", path.to_string_lossy());
            // The low bits flag a resource mapping; the image starts at the page.
            let base = module as usize & !0xffff;
            let found = find_slot(base, "d3d12.dll", "D3D12CreateDevice");
            println!("D3D12CreateDevice: {:?}", found.map(|(_, delayed)| if delayed { "delay-loaded" } else { "ordinary" }));
            assert!(found.is_some(), "no D3D12CreateDevice import");
            assert!(find_slot(base, "xinput1_4.dll", "XInputGetState").is_some(), "no XInputGetState import");
            assert!(find_slot(base, "d3d12.dll", "NoSuchFunction").is_none());
            FreeLibrary(module);
        }
    }
}
