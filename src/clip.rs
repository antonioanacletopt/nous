// 5.9: write text to the clipboard — the TUI's drag selection
// copies what the user SAW (the alternate screen + mouse capture
// removed the terminal's native selection; reading already existed
// in the opposite direction: tui::read_clipboard). Native Win32 FFI,
// zero dependencies, instant (no child process, no temp file).
// Fail-soft: on error the caller shows the status message.

use anyhow::Result;

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    #[link(name = "user32")]
    extern "system" {
        pub fn OpenClipboard(hwnd: *mut c_void) -> i32;
        pub fn EmptyClipboard() -> i32;
        pub fn SetClipboardData(format: u32, hmem: *mut c_void) -> *mut c_void;
        pub fn CloseClipboard() -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GlobalAlloc(flags: u32, size: usize) -> *mut c_void;
        pub fn GlobalLock(hmem: *mut c_void) -> *mut c_void;
        pub fn GlobalUnlock(hmem: *mut c_void) -> i32;
        pub fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
    }
}

/// Copies text to the clipboard (UTF-16, CF_UNICODETEXT). On
/// success the memory becomes the clipboard's (not freed);
/// on failure everything that was allocated is freed.
pub fn set_text(text: &str) -> Result<()> {
    if text.is_empty() {
        anyhow::bail!("{}", crate::lang::ct("clip_vazio"));
    }
    #[cfg(windows)]
    {
        const CF_UNICODETEXT: u32 = 13;
        const GMEM_MOVEABLE: u32 = 2;
        let data: Vec<u16> = text
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            if win::OpenClipboard(std::ptr::null_mut()) == 0 {
                anyhow::bail!("{}", crate::lang::ct("clip_abrir"));
            }
            win::EmptyClipboard();
            let h = win::GlobalAlloc(GMEM_MOVEABLE, data.len() * 2);
            if h.is_null() {
                win::CloseClipboard();
                anyhow::bail!("{}", crate::lang::ct("clip_mem"));
            }
            let p = win::GlobalLock(h);
            if p.is_null() {
                win::GlobalFree(h);
                win::CloseClipboard();
                anyhow::bail!("{}", crate::lang::ct("clip_escrever"));
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p as *mut u16, data.len());
            win::GlobalUnlock(h);
            let posted = !win::SetClipboardData(CF_UNICODETEXT, h).is_null();
            win::CloseClipboard();
            if !posted {
                // only on failure the memory stays ours
                win::GlobalFree(h);
                anyhow::bail!("{}", crate::lang::ct("clip_rejeita"));
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        anyhow::bail!("{}", crate::lang::ct("clip_windows"));
    }
}
