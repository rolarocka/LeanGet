//! Off-UI-thread clipboard text reader (RB-25, P-11).
//!
//! GPUI's `read_from_clipboard` calls the Win32 clipboard synchronously on the
//! calling thread, so the clipboard poller in `MainView` would block the UI
//! thread whenever another application briefly holds the clipboard open. This
//! module reads `CF_UNICODETEXT` directly and is only called from the
//! background executor; it retries only a temporarily locked clipboard, never a
//! clipboard that simply holds no text.

use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

/// `CF_UNICODETEXT` is a stable Win32 standard format (13).
const CF_UNICODETEXT_FORMAT: u32 = 13;
const OPEN_ATTEMPTS: u32 = 5;
const OPEN_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(10);
/// Hard cap on UTF-16 code units copied out of `CF_UNICODETEXT` (512 KiB). Prevents copying
/// multi-megabyte clipboard payloads (e.g. large logs or base64 blobs) into a `String` on every
/// background poll while still fitting large multi-URL pastes.
const MAX_CLIPBOARD_UTF16_UNITS: usize = 256 * 1024;

/// Outcome of one clipboard read (P-11): the poller must not retry a clipboard that simply
/// holds no Unicode text, and must not mark a locked/unreadable clipboard as handled.
pub enum ClipboardRead {
    /// The clipboard holds Unicode text.
    Text(String),
    /// The clipboard was opened but has no Unicode text (image, files, ...): final for this
    /// poll, no sleep/retry.
    NoText,
    /// `OpenClipboard` (or the data lock) stayed unavailable for the whole retry budget; the
    /// next poll should try again.
    Unavailable,
}

/// One non-blocking open attempt.
enum ReadAttempt {
    Text(String),
    NoText,
    Busy,
}

/// Reads the clipboard's Unicode text, retrying only while the clipboard is temporarily busy.
pub fn read_clipboard() -> ClipboardRead {
    for attempt in 0..OPEN_ATTEMPTS {
        match try_read_text() {
            ReadAttempt::Text(text) => return ClipboardRead::Text(text),
            ReadAttempt::NoText => return ClipboardRead::NoText,
            ReadAttempt::Busy => {}
        }
        if attempt + 1 < OPEN_ATTEMPTS {
            std::thread::sleep(OPEN_RETRY_DELAY);
        }
    }
    ClipboardRead::Unavailable
}

/// Reads the clipboard's Unicode text, or `None` when there is no text or the
/// clipboard stays unavailable. Never called from the UI thread.
pub fn read_text() -> Option<String> {
    match read_clipboard() {
        ClipboardRead::Text(text) => Some(text),
        ClipboardRead::NoText | ClipboardRead::Unavailable => None,
    }
}

/// Lock-free clipboard change counter (P-11): the poller compares it before reading, so an
/// unchanged clipboard costs neither an executor spawn nor an `OpenClipboard` call. It is
/// bumped by Windows whenever any application changes the clipboard contents (0 when the
/// caller cannot access the clipboard).
pub fn sequence_number() -> u32 {
    // SAFETY: `GetClipboardSequenceNumber` takes no arguments, has no failure mode and does
    // not touch any memory owned by the caller.
    unsafe { GetClipboardSequenceNumber() }
}

/// One non-blocking attempt after opening the clipboard.
fn try_read_text() -> ReadAttempt {
    // SAFETY: `OpenClipboard(None)` associates the clipboard with this
    // thread; every successful open is paired with `CloseClipboard` before
    // returning. `GlobalLock` returns a live pointer for the duration until
    // `GlobalUnlock`; before forming a `&[u16]` we verify non-null, `u16`
    // alignment, `size >= 2`, and cap the element count at
    // `MAX_CLIPBOARD_UTF16_UNITS` so the slice cannot overflow or outlive the
    // lock (`decode_clipboard_utf16` copies into an owned `String`).
    unsafe {
        if OpenClipboard(None).is_err() {
            return ReadAttempt::Busy;
        }
        let result = if IsClipboardFormatAvailable(CF_UNICODETEXT_FORMAT).is_err() {
            // Opened, but no Unicode text is offered: retrying within this poll cannot help.
            ReadAttempt::NoText
        } else {
            match GetClipboardData(CF_UNICODETEXT_FORMAT) {
                Err(_) => ReadAttempt::Busy,
                Ok(handle) => {
                    let global = HGLOBAL(handle.0);
                    let size = GlobalSize(global);
                    if size < 2 {
                        ReadAttempt::NoText
                    } else {
                        let ptr = GlobalLock(global);
                        if ptr.is_null() {
                            ReadAttempt::Busy
                        } else if !ptr.cast::<u16>().is_aligned() {
                            let _ = GlobalUnlock(global);
                            ReadAttempt::NoText
                        } else {
                            let bounded_units = (size / 2).min(MAX_CLIPBOARD_UTF16_UNITS);
                            let units =
                                std::slice::from_raw_parts(ptr.cast::<u16>(), bounded_units);
                            let text = decode_clipboard_utf16(units);
                            let _ = GlobalUnlock(global);
                            ReadAttempt::Text(text)
                        }
                    }
                }
            }
        };
        let _ = CloseClipboard();
        result
    }
}

/// Decodes NUL-terminated UTF-16 clipboard units; unterminated or truncated buffers decode
/// up to the available length (backing off a trailing lone high surrogate) instead of panicking.
fn decode_clipboard_utf16(units: &[u16]) -> String {
    let mut end = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());
    // Avoid emitting a replacement character if truncation split a UTF-16 surrogate pair.
    if end > 0 && (0xD800..=0xDBFF).contains(&units[end - 1]) {
        end -= 1;
    }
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

    #[test]
    fn truncated_utf16_drops_trailing_high_surrogate() {
        // U+1F600 encodes as [0xD83D, 0xDE00]; truncating after the high surrogate must not emit U+FFFD.
        let units = [b'a' as u16, 0xD83D];
        assert_eq!(decode_clipboard_utf16(&units), "a");
    }
}
