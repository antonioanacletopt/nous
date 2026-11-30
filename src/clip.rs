// 5.9: escrever texto no clipboard — a selecao por arrastar da TUI
// copia o que o user VIU (a alternate screen + a captura do rato
// tiraram a selecao nativa do terminal; a leitura ja existia no
// sentido oposto: tui::ler_clipboard). FFI Win32 nativa, zero
// dependencias, instantaneo (sem processo filho, sem temp file).
// Fail-soft: em erro o caller mostra a mensagem de estado.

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

/// copia texto para o clipboard (UTF-16, CF_UNICODETEXT). No
/// sucesso a memoria passa a ser do clipboard (nao se liberta);
/// nas falhas tudo o que foi alocado e libertado
pub fn set_texto(texto: &str) -> Result<()> {
    if texto.is_empty() {
        anyhow::bail!("sem texto para copiar");
    }
    #[cfg(windows)]
    {
        const CF_UNICODETEXT: u32 = 13;
        const GMEM_MOVEABLE: u32 = 2;
        let data: Vec<u16> = texto
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            if win::OpenClipboard(std::ptr::null_mut()) == 0 {
                anyhow::bail!("clipboard: nao consegui abrir");
            }
            win::EmptyClipboard();
            let h = win::GlobalAlloc(GMEM_MOVEABLE, data.len() * 2);
            if h.is_null() {
                win::CloseClipboard();
                anyhow::bail!("clipboard: sem memoria");
            }
            let p = win::GlobalLock(h);
            if p.is_null() {
                win::GlobalFree(h);
                win::CloseClipboard();
                anyhow::bail!("clipboard: nao consegui escrever");
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p as *mut u16, data.len());
            win::GlobalUnlock(h);
            let posto = !win::SetClipboardData(CF_UNICODETEXT, h).is_null();
            win::CloseClipboard();
            if !posto {
                // so na falha a memoria continua nossa
                win::GlobalFree(h);
                anyhow::bail!("clipboard: o sistema rejeitou o texto");
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = texto;
        anyhow::bail!("clipboard: apenas Windows nesta versao");
    }
}
