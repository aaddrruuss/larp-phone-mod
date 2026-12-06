//! Replacing one entry of `larp.exe`'s import address table.

use std::ffi::{CStr, c_void};

use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

/// Points `larp.exe`'s import of `dll!function` at `hook`; returns what it
/// pointed at, or `None` when there is no such import.
///
/// # Safety
/// `hook` must have the imported function's signature.
pub unsafe fn patch(dll: &str, function: &str, hook: usize) -> Option<usize> {
    // SAFETY: the process' main module, a mapped PE image; every offset read
    // is from its own headers.
    unsafe {
        let base = GetModuleHandleW(std::ptr::null()) as usize;
        let at = |rva: u32| (base + rva as usize) as *const u8;
        let pe = base + *(at(0x3c) as *const u32) as usize;
        // Optional header at pe + 24; the import directory is entry 1 of the
        // data directories at offset 112 of a PE32+ optional header.
        let import_rva = *((pe + 24 + 112 + 8) as *const u32);
        if import_rva == 0 {
            return None;
        }
        let mut desc = at(import_rva) as *const [u32; 5];
        while (*desc)[3] != 0 {
            let [names_rva, _, _, name_rva, iat_rva] = *desc;
            let name = CStr::from_ptr(at(name_rva).cast()).to_string_lossy();
            if name.eq_ignore_ascii_case(dll) {
                let mut names = at(if names_rva != 0 { names_rva } else { iat_rva }) as *const u64;
                let mut slot = at(iat_rva) as *mut usize;
                while *names != 0 {
                    if *names >> 63 == 0 {
                        let entry = CStr::from_ptr(at(*names as u32 + 2).cast());
                        if entry.to_bytes() == function.as_bytes() {
                            let mut old = 0;
                            if VirtualProtect(slot as *const c_void, 8, PAGE_READWRITE, &mut old) == 0 {
                                return None;
                            }
                            let was = std::ptr::replace(slot, hook);
                            VirtualProtect(slot as *const c_void, 8, old, &mut old);
                            return Some(was);
                        }
                    }
                    names = names.add(1);
                    slot = slot.add(1);
                }
            }
            desc = desc.add(1);
        }
        None
    }
}
