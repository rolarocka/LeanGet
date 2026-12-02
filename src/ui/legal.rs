//! Legal notices shown under Settings > About. The texts are embedded so a lone `leanget.exe`
//! (for example the standalone release asset) still carries its license and the third-party
//! notices that MIT/BSD/Apache-2.0 require for binary distributions.

use std::path::PathBuf;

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

/// Where embedded notices are unpacked before being opened in the default text viewer.
fn notices_dir() -> PathBuf {
    std::env::temp_dir().join("LeanGet-notices")
}

/// Writes `text` to `<temp>\LeanGet-notices\<file_name>` and opens it with the shell.
pub fn open_embedded_text(file_name: &str, text: &str) -> Result<(), String> {
    let path = notices_dir().join(file_name);
    write_atomic(&path, text.as_bytes()).map_err(|err| format!("could not write {file_name}: {err}"))?;
    shell::open_file(path);
    Ok(())
}

/// Same as [`open_embedded_text`] but writes and opens on a dedicated thread, so a slow antivirus
/// scan of the freshly written temp file cannot stall a GPUI click handler.
pub fn open_embedded_text_async(file_name: &'static str, text: &'static str) {
    let _ = std::thread::Builder::new()
        .name("leanget-legal-open".to_string())
        .spawn(move || {
            let path = notices_dir().join(file_name);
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
    crate::io::diag::note(message);
    eprintln!("[leanget] {message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_texts_are_the_real_documents() {
        assert!(LICENSE_TEXT.contains("GNU GENERAL PUBLIC LICENSE"));
        assert!(LICENSE_TEXT.contains("Version 3, 29 June 2007"));
        assert!(THIRD_PARTY_TEXT.contains("MIT License") || THIRD_PARTY_TEXT.contains("Permission is hereby granted"));
        assert!(THIRD_PARTY_TEXT.contains("Apache License"));
        assert!(PRIVACY_TEXT.contains("Privacy Policy for LeanGet"));
    }
}
