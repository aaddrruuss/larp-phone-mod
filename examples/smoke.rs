//! Loads the mod, then a file named like larp's title image that is not it:
//! the mod must say so in its log and leave the process alone.
fn main() {
    let dir = std::env::args().nth(1).expect("folder with the two DLLs");
    let load = |name: &str| {
        let path: Vec<u16> = format!("{dir}/{name}").encode_utf16().chain(Some(0)).collect();
        // SAFETY: a NUL-terminated path.
        !unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(path.as_ptr()) }.is_null()
    };
    println!("mod loaded: {}", load("larp_phone_web.dll"));
    println!("fake title loaded: {}", load("larp-image-b99f876b74d4a77f.dll"));
    // Through the import the mod replaced: still the real answer (no app open).
    // SAFETY: a plain key query.
    let shift = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x10) };
    println!("GetAsyncKeyState through the hook: {shift}");
}
