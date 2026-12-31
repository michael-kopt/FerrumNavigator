//! Text to and from the clipboard.

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::core::{Error, Result};

pub fn set_text(owner: HWND, text: &str) -> Result<()> {
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    // SAFETY: the memory is as large as what is copied into it, and is
    // unlocked before the clipboard takes it over; when that fails it is
    // freed here. The clipboard is closed on every way out after opening.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, wide.len() * size_of::<u16>())?;
        let target = GlobalLock(memory).cast::<u16>();
        if target.is_null() {
            let error = Error::from_thread();
            let _ = GlobalFree(Some(memory));
            return Err(error);
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), target, wide.len());
        // Reports an error when the lock count drops to zero, as it should.
        let _ = GlobalUnlock(memory);
        let given = OpenClipboard(Some(owner)).and_then(|()| {
            let given = EmptyClipboard()
                .and_then(|()| SetClipboardData(CF_UNICODETEXT.0.into(), Some(HANDLE(memory.0))));
            let _ = CloseClipboard();
            given.map(drop)
        });
        if given.is_err() {
            let _ = GlobalFree(Some(memory));
        }
        given
    }
}

/// The text on the clipboard, if there is any.
pub fn text(owner: HWND) -> Option<String> {
    // SAFETY: the memory belongs to the clipboard and is only read while that
    // is open; its size says where it ends at the latest.
    unsafe {
        OpenClipboard(Some(owner)).ok()?;
        let read = || {
            let memory = HGLOBAL(GetClipboardData(CF_UNICODETEXT.0.into()).ok()?.0);
            let units = GlobalLock(memory).cast::<u16>();
            if units.is_null() {
                return None;
            }
            let all = std::slice::from_raw_parts(units, GlobalSize(memory) / size_of::<u16>());
            let text = all.split(|&unit| unit == 0).next().unwrap_or_default();
            let text = String::from_utf16_lossy(text);
            let _ = GlobalUnlock(memory);
            Some(text)
        };
        let text = read();
        let _ = CloseClipboard();
        text
    }
}
