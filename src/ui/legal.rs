//! Legal notices shown under Settings > About. The texts are embedded so a lone `leanget.exe`
//! (for example the standalone release asset) still carries its license and the third-party
//! notices that MIT/BSD/Apache-2.0 require for binary distributions.

use std::path::PathBuf;

use crate::core::log_redact::redact_log_text;
use crate::io::atomic_fs::write_atomic;
use crate::ui::shell;

pub const COPYRIGHT_LINE: &str = "Copyright © 2026 rolarocka";
pub const REPOSITORY_URL: &str = "https://github.com/rolarocka/LeanGet";
/// Short warranty/license notice (GPL-3.0 section 5(d)), shown in the About card.
pub const WARRANTY_NOTICE: &str = "LeanGet is free software under the GNU General Public License v3.0 only. \
It comes with ABSOLUTELY NO WARRANTY; you may redistribute it under the terms of that license.";

pub const LICENSE_TEXT: &str = include_str!("../../LICENSE");
pub const THIRD_PARTY_TEXT: &str = include_str!("../../THIRD_PARTY_LICENSES.txt");
pub const PRIVACY_TEXT: &str = include_str!("../../PRIVACY.md");

static NOTICES_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Creates a fresh, exclusively-owned notices folder under temp. A fixed
/// predictable folder could be pre-planted as a junction and redirect the
/// write (and the subsequent shell open); an existing candidate is retried
/// under a new name instead of being reused.
fn create_notices_dir() -> Result<PathBuf, String> {
    for _ in 0..100 {
        let seq = NOTICES_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let candidate = std::env::temp_dir().join(format!(
            "LeanGet-notices.{}.{seq}.{nanos}",
            std::process::id()
        ));
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.to_string()),
        }
    }
    Err("could not create a unique notices folder".to_string())
}

/// Writes `text` into a fresh temp notices folder and opens it with the shell.
pub fn open_embedded_text(file_name: &str, text: &str) -> Result<(), String> {
    let path = create_notices_dir()?.join(file_name);
    write_atomic(&path, text.as_bytes())
        .map_err(|err| format!("could not write {file_name}: {err}"))?;
    shell::open_file(path);
    Ok(())
}

/// Same as [`open_embedded_text`] but writes and opens on a dedicated thread, so a slow antivirus
/// scan of the freshly written temp file cannot stall a GPUI click handler.
pub fn open_embedded_text_async(file_name: &'static str, text: &'static str) {
    let _ = std::thread::Builder::new()
        .name("leanget-legal-open".to_string())
        .spawn(move || {
            let path = match create_notices_dir() {
                Ok(dir) => dir.join(file_name),
                Err(err) => {
                    report_legal_error(&format!("could not write {file_name}: {err}"));
                    return;
                }
            };
            if let Err(err) = write_atomic(&path, text.as_bytes()) {
                report_legal_error(&format!("could not write {file_name}: {err}"));
                return;
            }
            if let Err(err) = shell::open_file_blocking(&path) {
                report_legal_error(&format!("could not open {file_name}: {err}"));
            }
        });
}

/// Legal-file errors are best-effort (the app must not fail because a viewer is missing), but they
/// should be visible in the log next to the other diagnostics.
fn report_legal_error(message: &str) {
    // LG-SEC-02 hardening: callers format error Display values into
    // `message`; redact before either sink (diag::note also redacts).
    let message = redact_log_text(message);
    crate::io::diag::note(&message);
    eprintln!("[leanget] {message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_dirs_are_fresh_and_exclusive() {
        let first = create_notices_dir().expect("first dir");
        let second = create_notices_dir().expect("second dir");
        assert_ne!(first, second);
        assert!(first.is_dir() && second.is_dir());
        let _ = std::fs::remove_dir_all(&first);
        let _ = std::fs::remove_dir_all(&second);
    }

    #[test]
    fn embedded_texts_are_the_real_documents() {
        assert!(LICENSE_TEXT.contains("GNU GENERAL PUBLIC LICENSE"));
        assert!(LICENSE_TEXT.contains("Version 3, 29 June 2007"));
        assert!(
            THIRD_PARTY_TEXT.contains("MIT License")
                || THIRD_PARTY_TEXT.contains("Permission is hereby granted")
        );
        assert!(THIRD_PARTY_TEXT.contains("Apache License"));
        assert!(PRIVACY_TEXT.contains("Privacy Policy for LeanGet"));
    }
}
