//! Legal notices shown under Settings > About. The texts are embedded so a lone `leanget.exe`
//! (for example the standalone release asset) still carries its license and the third-party
//! notices that MIT/BSD/Apache-2.0 require for binary distributions.

use std::path::PathBuf;

use crate::io::{atomic_fs::write_atomic, win32_shell};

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
    win32_shell::open_file(&path).map_err(|err| format!("could not open {file_name}: {err}"))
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
