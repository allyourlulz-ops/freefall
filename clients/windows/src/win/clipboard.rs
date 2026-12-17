//! The clipboard on Windows: `copy X Y W H` puts the brain's PNG on it as the
//! registered "PNG" format (what browsers, chat and image apps paste). The
//! picture is validated by the session (`clients/core/src/clipboard.rs`).

use freefall_client_core::backend::Clipboard;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalFree, GlobalLock, GlobalUnlock};
use windows::core::w;

pub struct WinClipboard;

/// Put `png` on the clipboard, replacing what was there. Another app may
/// hold the clipboard for a moment: it is retried a few times.
fn write_png(png: &[u8]) -> Result<(), String> {
    if png.is_empty() {
        return Err("clipboard: no picture".into());
    }
    let mut opened = false;
    for _ in 0..10 {
        // SAFETY: OpenClipboard on no window; CloseClipboard is paired below.
        if unsafe { OpenClipboard(None) }.is_ok() {
            opened = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if !opened {
        return Err("clipboard: could not open the clipboard".into());
    }
    // SAFETY: the memory handle is either freed here or owned by the
    // clipboard; the clipboard is closed on every path.
    let result = unsafe {
        let r = (|| -> Result<(), String> {
            EmptyClipboard().map_err(|e| format!("clipboard: empty: {e}"))?;
            let format = RegisterClipboardFormatW(w!("PNG"));
            if format == 0 {
                return Err("clipboard: no PNG format".into());
            }
            let h = GlobalAlloc(GMEM_MOVEABLE, png.len()).map_err(|e| format!("clipboard: alloc: {e}"))?;
            let p = GlobalLock(h);
            if p.is_null() {
                let _ = GlobalFree(Some(h));
                return Err("clipboard: lock".into());
            }
            std::ptr::copy_nonoverlapping(png.as_ptr(), p as *mut u8, png.len());
            let _ = GlobalUnlock(h);
            if let Err(e) = SetClipboardData(format, Some(HANDLE(h.0))) {
                let _ = GlobalFree(Some(h));
                return Err(format!("clipboard: set: {e}"));
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        r
    };
    result
}

impl Clipboard for WinClipboard {
    fn write_png(&mut self, png: &[u8]) -> Result<(), String> {
        write_png(png)
    }
}
