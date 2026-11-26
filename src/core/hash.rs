use std::fs::File;
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

/// Computes lowercase hex SHA-256 of `path` using a 64 KiB streaming buffer.
pub fn compute_sha256_hex(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

/// Extracts a 64-character hex SHA-256 token from clipboard or text, normalized to lowercase.
pub fn extract_sha256_from_text(text: &str) -> Option<String> {
    for token in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(token.to_ascii_lowercase());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn computes_known_sha256_and_extracts_from_text() {
        let dir = std::env::temp_dir().join(format!("leanget_sha_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("hello.txt");
        fs::write(&file, b"abc").expect("write");

        let digest = compute_sha256_hex(&file).expect("hash");
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let clip = format!("SHA256: {}  hello.txt", digest.to_ascii_uppercase());
        assert_eq!(extract_sha256_from_text(&clip), Some(digest));
        assert_eq!(extract_sha256_from_text("not a hash"), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
