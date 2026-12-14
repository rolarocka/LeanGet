//! Off-UI-thread clipboard text reader (RB-25).
//!
//! GPUI's `read_from_clipboard` calls the Win32 clipboard synchronously on the
//! calling thread, so the clipboard poller in `MainView` would block the UI
//! thread whenever another application briefly holds the clipboard open. This
//! module reads `CF_UNICODETEXT` directly and is only called from the
//! background executor; it retries a held clipboard a few times instead of
//! dropping a poll.

use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

/// `CF_UNICODETEXT` is a stable Win32 standard format (13).
const CF_UNICODETEXT_FORMAT: u32 = 13;
const OPEN_ATTEMPTS: u32 = 5;
const OPEN_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(10);

/// Reads the clipboard's Unicode text, or `None` when there is no text or the
/// clipboard stays unavailable. Never called from the UI thread.
pub fn read_text() -> Option<String> {
    for attempt in 0..OPEN_ATTEMPTS {
        if let Some(text) = try_read_text() {
            return Some(text);
        }
        if attempt + 1 < OPEN_ATTEMPTS {
            std::thread::sleep(OPEN_RETRY_DELAY);
        }
    }
    None
}

/// One non-blocking attempt after opening the clipboard.
fn try_read_text() -> Option<String> {
    // SAFETY: `OpenClipboard(None)` associates the clipboard with this
    // thread; every successful open is paired with `CloseClipboard` before
    // returning. Global memory is only read while locked and the lock is
    // released before the handle is used by anything else.
    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let result = if IsClipboardFormatAvailable(CF_UNICODETEXT_FORMAT).is_err() {
            None
        } else {
            GetClipboardData(CF_UNICODETEXT_FORMAT).ok().and_then(|handle| {
                let global = HGLOBAL(handle.0);
                let size = GlobalSize(global);
                if size < 2 {
                    return None;
                }
                let ptr = GlobalLock(global);
                if ptr.is_null() {
                    return None;
                }
                let units = std::slice::from_raw_parts(ptr.cast::<u16>(), size / 2);
                let text = decode_clipboard_utf16(units);
                let _ = GlobalUnlock(global);
                Some(text)
            })
        };
        let _ = CloseClipboard();
        result
    }
}

/// Decodes NUL-terminated UTF-16 clipboard units; unterminated buffers decode
/// up to the available length instead of panicking.
fn decode_clipboard_utf16(units: &[u16]) -> String {
    let end = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_nul_terminated_utf16_and_unterminated_buffers() {
        let units: Vec<u16> = "https://example.com/a.zip"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        assert_eq!(decode_clipboard_utf16(&units), "https://example.com/a.zip");
        let unterminated: Vec<u16> = "abc".encode_utf16().collect();
        assert_eq!(decode_clipboard_utf16(&unterminated), "abc");
        assert_eq!(decode_clipboard_utf16(&[]), "");
    }
}
