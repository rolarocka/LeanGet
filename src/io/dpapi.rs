//! DPAPI sealing for secrets that must persist at rest (currently: download referrers,
//! which often carry signed page-URL tokens). Values are sealed with the current Windows
//! user's DPAPI master key (`CryptProtectData`, no UI) plus an application-specific entropy
//! value and stored as `dpapi1:<base64>`; other users/machines cannot unseal them, and
//! callers drop the value (with a log line) instead of guessing. Blobs sealed by older
//! builds without the entropy still unseal through the legacy no-entropy fallback (RB-09).

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::PCWSTR;

/// Stored-value prefix marking DPAPI-sealed text (versioned for future algorithm changes).
pub(crate) const SEALED_PREFIX: &str = "dpapi1:";

/// RB-09: static application entropy mixed into new DPAPI seals. The marker is prepended to
/// the plaintext before sealing so a value sealed with the entropy is distinguishable from a
/// legacy no-entropy blob without changing the stored `dpapi1:` prefix.
const APP_ENTROPY: &[u8] = b"LeanGet.DPAPI.v1";
const ENTROPY_MARKER: &[u8] = b"leanget-dpapi-entropy-v1\0";

fn entropy_blob() -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: APP_ENTROPY.len() as u32,
        pbData: APP_ENTROPY.as_ptr().cast_mut(),
    }
}

/// Best-effort volatile zeroing for short-lived plaintext buffers (zero extra dependencies).
fn zeroize_bytes(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        // SAFETY: `byte` is a valid, aligned mutable reference inside `buf`.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// RAII owner for a DPAPI output blob (`LocalFree` on drop, optional plaintext zeroing).
struct BlobGuard {
    ptr: *mut u8,
    len: usize,
    zeroize: bool,
}

impl Drop for BlobGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            if self.zeroize && self.len > 0 {
                // SAFETY: `self.ptr` is a valid `self.len`-byte buffer allocated by DPAPI.
                let slice = unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) };
                zeroize_bytes(slice);
            }
            // SAFETY: `self.ptr` was allocated by CryptProtectData/CryptUnprotectData.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.ptr.cast())));
            }
        }
    }
}

fn crypt_blob(data: &[u8]) -> Result<CRYPT_INTEGER_BLOB, String> {
    // LG-012: never truncate a huge input into the FFI length field.
    let cb_data =
        u32::try_from(data.len()).map_err(|_| "value is too large for DPAPI".to_string())?;
    Ok(CRYPT_INTEGER_BLOB {
        cbData: cb_data,
        pbData: data.as_ptr().cast_mut(),
    })
}

fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.is_empty() {
        return Err("cannot DPAPI-protect an empty value".to_string());
    }
    let mut marked = Vec::with_capacity(ENTROPY_MARKER.len() + data.len());
    marked.extend_from_slice(ENTROPY_MARKER);
    marked.extend_from_slice(data);
    let input = crypt_blob(&marked)?;
    let entropy = entropy_blob();
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` borrows `marked` and `entropy` borrows the static APP_ENTROPY for the
    // call only; no prompt struct and no reserved parameter are used, and the UI-forbidden
    // flag keeps a headless GUI build from ever showing a DPAPI prompt. The output blob is
    // freed by `BlobGuard` after copying.
    let call_result = unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            Some(&entropy as *const CRYPT_INTEGER_BLOB),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("CryptProtectData failed: {e}"))
    };
    zeroize_bytes(&mut marked);
    call_result?;
    let guard = BlobGuard {
        ptr: output.pbData,
        len: output.cbData as usize,
        zeroize: false,
    };
    // LG-012: a zero-length result may come back with a null data pointer;
    // 'from_raw_parts' would be undefined behaviour for that combination.
    if output.cbData == 0 || output.pbData.is_null() {
        // Non-empty input was guarded above, so an empty success result is an
        // anomaly: report failure instead of handing callers an empty "sealed"
        // value they might store as if it were the secret.
        return Err("CryptProtectData succeeded with an empty result".to_string());
    }
    // SAFETY: on success the output blob is a valid `cbData`-byte buffer owned by `guard`.
    let sealed =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    drop(guard);
    Ok(sealed)
}

fn unprotect_raw(data: &[u8], entropy: Option<&CRYPT_INTEGER_BLOB>) -> Result<Vec<u8>, String> {
    let input = crypt_blob(data)?;
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: same call discipline as `protect`; `input` borrows `data` and `entropy`
    // borrows its caller-owned blob for the call only. The output blob is zeroed and freed
    // after copying.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            entropy.map(|blob| blob as *const CRYPT_INTEGER_BLOB),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("CryptUnprotectData failed: {e}"))?;
    }
    let guard = BlobGuard {
        ptr: output.pbData,
        len: output.cbData as usize,
        zeroize: true,
    };
    // LG-012: a zero-length result may come back with a null data pointer;
    // 'from_raw_parts' would be undefined behaviour for that combination.
    if output.cbData == 0 || output.pbData.is_null() {
        // Mirror protect: a legitimately sealed value is never empty
        // (protect rejects empty input), so this is an anomaly, not `Some("")`.
        return Err("CryptUnprotectData succeeded with an empty result".to_string());
    }
    // SAFETY: on success the output blob is a valid `cbData`-byte buffer owned by `guard`.
    let plain =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    drop(guard);
    Ok(plain)
}

fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.is_empty() {
        return Err("cannot DPAPI-unprotect an empty value".to_string());
    }
    let entropy = entropy_blob();
    match unprotect_raw(data, Some(&entropy)) {
        // New seals carry the marker; keep the payload explicit so a future entropy version can
        // migrate cleanly instead of silently returning marked bytes.
        Ok(mut plain) => {
            let result = match plain.strip_prefix(ENTROPY_MARKER) {
                Some(stripped) => Ok(stripped.to_vec()),
                None => Err("DPAPI value has an unexpected entropy payload marker".to_string()),
            };
            zeroize_bytes(&mut plain);
            result
        }
        // RB-09 migration: blobs sealed by older builds used no entropy.
        // LG-045: retirement of this legacy fallback is planned once no
        // pre-entropy blobs remain in the wild (Wave 3 in the review doc).
        // LG-045: retirement of this legacy fallback is planned once no
        // pre-entropy blobs remain in the wild (Wave 3 in the review doc).
        // LG-045: retirement of this legacy fallback is planned once no
        // pre-entropy blobs remain in the wild (Wave 3 in the review doc).
        // LG-045: retirement of this legacy no-entropy fallback is planned
        // for a future release (see the 2026-12-23 review, Wave 3); until
        // then it must stay for unsealing pre-marker blobs.
        Err(_) => unprotect_raw(data, None),
    }
}

fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    fn value(byte: u8) -> Result<u32, String> {
        match byte {
            b'A'..=b'Z' => Ok(u32::from(byte - b'A')),
            b'a'..=b'z' => Ok(u32::from(byte - b'a') + 26),
            b'0'..=b'9' => Ok(u32::from(byte - b'0') + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err("invalid base64 character".to_string()),
        }
    }
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err("base64 length is not a multiple of 4".to_string());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let total_chunks = bytes.len() / 4;
    for (chunk_idx, chunk) in bytes.chunks(4).enumerate() {
        let padding = chunk.iter().filter(|&&b| b == b'=').count();
        if padding > 2 {
            return Err("invalid base64 padding".to_string());
        }
        if padding > 0 {
            if chunk_idx + 1 != total_chunks {
                return Err("base64 padding is only valid in the final block".to_string());
            }
            let valid_positions = match padding {
                1 => chunk[3] == b'=',
                2 => chunk[2] == b'=' && chunk[3] == b'=',
                _ => false,
            };
            if !valid_positions {
                return Err("misplaced base64 padding".to_string());
            }
        }
        let mut n: u32 = 0;
        for (i, &byte) in chunk.iter().enumerate() {
            let bits = if byte == b'=' { 0 } else { value(byte)? };
            n |= bits << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if padding < 2 {
            out.push((n >> 8) as u8);
        }
        if padding < 1 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

/// Seals `plain` for storage. Empty text and already-sealed text pass through unchanged
/// (idempotent, so re-saving a loaded state never double-seals).
pub(crate) fn seal_for_storage(plain: &str) -> Result<String, String> {
    seal_for_storage_with(plain, protect)
}

/// [`seal_for_storage`] with an injectable protector, so the failure handling
/// at the call sites (abort the config save, drop the referrer) is testable
/// without a failing DPAPI (AR-009).
pub(crate) fn seal_for_storage_with<F>(plain: &str, protect: F) -> Result<String, String>
where
    F: FnOnce(&[u8]) -> Result<Vec<u8>, String>,
{
    if plain.is_empty() {
        return Ok(plain.to_string());
    }
    // Already-sealed values pass through only if they actually unprotect:
    // a crafted plaintext starting with the prefix must be sealed like any
    // other secret instead of being stored verbatim.
    if plain.starts_with(SEALED_PREFIX) && unseal_from_storage(plain).is_ok() {
        return Ok(plain.to_string());
    }
    Ok(format!(
        "{SEALED_PREFIX}{}",
        base64_encode(&protect(plain.as_bytes())?)
    ))
}

/// Reverses [`seal_for_storage`]. Plaintext values (state files from before sealing) pass
/// through unchanged (migration); sealed values that fail to decode/unprotect return
/// `Err` and the caller drops the value.
pub(crate) fn unseal_from_storage(stored: &str) -> Result<Option<String>, String> {
    let Some(encoded) = stored.strip_prefix(SEALED_PREFIX) else {
        return Ok(Some(stored.to_string()));
    };
    let bytes = base64_decode(encoded)?;
    let plain = unprotect(&bytes)?;
    match String::from_utf8(plain) {
        Ok(text) => Ok(Some(text)),
        Err(error) => {
            // WHY: FromUtf8Error owns the rejected plaintext allocation; clear it before drop.
            let mut bytes = error.into_bytes();
            zeroize_bytes(&mut bytes);
            Err("unsealed value is not valid UTF-8".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_unseal_roundtrip_and_plaintext_passthrough() {
        let sealed = seal_for_storage("https://example.com/page?token=SECRET").expect("seal");
        assert!(sealed.starts_with(SEALED_PREFIX), "{sealed}");
        assert!(!sealed.contains("SECRET"), "{sealed}");
        assert_eq!(
            unseal_from_storage(&sealed).expect("unseal").as_deref(),
            Some("https://example.com/page?token=SECRET")
        );
        // Idempotent re-seal and plaintext migration passthrough.
        assert_eq!(seal_for_storage(&sealed).expect("reseal"), sealed);
        assert_eq!(
            unseal_from_storage("https://example.com/plain").expect("plain"),
            Some("https://example.com/plain".to_string())
        );
        assert_eq!(seal_for_storage("").expect("empty"), "");
    }

    /// RB-09 fixture: a blob sealed the way older builds did (no application entropy).
    fn seal_legacy_without_entropy(plain: &str) -> String {
        let input = crypt_blob(plain.as_bytes()).expect("legacy blob");
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: same call discipline as `protect`, with no entropy blob.
        unsafe {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .expect("legacy CryptProtectData");
        }
        assert!(
            !output.pbData.is_null() && output.cbData > 0,
            "legacy CryptProtectData returned an empty output buffer"
        );
        let guard = BlobGuard {
            ptr: output.pbData,
            len: output.cbData as usize,
            zeroize: false,
        };
        // SAFETY: the successful call returned a non-null DPAPI allocation with a non-zero
        // byte length, and the guard owns that allocation for the duration of this copy.
        let sealed =
            unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
        drop(guard);
        format!("{SEALED_PREFIX}{}", base64_encode(&sealed))
    }

    #[test]
    fn legacy_no_entropy_blob_still_unseals() {
        let legacy = seal_legacy_without_entropy("https://example.com/legacy?token=OLD");
        assert_eq!(
            unseal_from_storage(&legacy)
                .expect("legacy unseal")
                .as_deref(),
            Some("https://example.com/legacy?token=OLD")
        );
        // New seals use the entropy path (and still round-trip).
        let fresh = seal_for_storage("https://example.com/new?token=NEW").expect("seal");
        assert_eq!(
            unseal_from_storage(&fresh)
                .expect("fresh unseal")
                .as_deref(),
            Some("https://example.com/new?token=NEW")
        );
    }

    #[test]
    fn corrupt_sealed_values_are_errors() {
        assert!(unseal_from_storage("dpapi1:!!!").is_err());
        assert!(
            unseal_from_storage("dpapi1:aGVsbG8=").is_err(),
            "valid base64, not DPAPI"
        );
    }

    #[test]
    fn invalid_utf8_plaintext_is_rejected_after_unsealing() {
        let sealed = base64_encode(&protect(&[0xff]).expect("protect arbitrary bytes"));
        let stored = format!("{SEALED_PREFIX}{sealed}");
        assert_eq!(
            unseal_from_storage(&stored).expect_err("invalid UTF-8 must fail"),
            "unsealed value is not valid UTF-8"
        );
    }

    #[test]
    fn base64_decode_rejects_misplaced_or_non_final_padding() {
        assert!(base64_decode("=AAA").is_err());
        assert!(base64_decode("A=AA").is_err());
        assert!(base64_decode("AA=A").is_err());
        assert!(base64_decode("AA==AAAA").is_err());
        assert_eq!(base64_decode("aGVsbG8=").expect("valid"), b"hello");
    }

    #[test]
    fn seal_failure_propagates_from_injected_protector() {
        // AR-009 seam: callers abort/drop on Err; prove the injected failure
        // reaches them instead of producing a storable value.
        let err = seal_for_storage_with("https://user:secret@proxy.example:8080", |_| {
            Err("boom".to_string())
        })
        .expect_err("seal must fail");
        assert!(err.contains("boom"), "{err}");
        // The empty passthrough never reaches the protector.
        assert_eq!(
            seal_for_storage_with("", |_| Err("boom".to_string())).expect("empty"),
            ""
        );
    }
}
