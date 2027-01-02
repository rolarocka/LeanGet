//! RB-38: deterministic, dependency-free fuzz-style robustness harness for the parser surface.
//!
//! Real libFuzzer targets (cargo-fuzz) need a nightly toolchain and a second manifest/lockfile
//! (which RB-30 deliberately removed), so this harness mutates seeded corpora with a fixed-seed
//! xorshift PRNG and asserts that every parser returns a value or an error without panicking
//! or hanging. It runs in the normal gate and is reproducible on every machine.

use leanget::core::filename::{resolve_filename, sanitize_windows_filename};
use leanget::core::log_redact::redact_log_text;
use leanget::core::remote_zip::{
    local_payload_offset, parse_central_dir_bounds, parse_entries_from_central_dir,
};
use leanget::io::ipc::decode_request;
use leanget::io::ipc_trust::validate_pipe_response_line;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    fn byte(&mut self) -> u8 {
        (self.next() >> 24) as u8
    }
}

const MAX_MUTANT_BYTES: usize = 8 * 1024;

fn mutate(rng: &mut Rng, seed: &[u8]) -> Vec<u8> {
    let mut out = seed.to_vec();
    if out.is_empty() {
        out.push(rng.byte());
    }
    let steps = 1 + rng.below(8);
    for _ in 0..steps {
        match rng.below(6) {
            0 => {
                let i = rng.below(out.len());
                out[i] ^= 1 << rng.below(8);
            }
            1 => {
                let i = rng.below(out.len());
                out[i] = rng.byte();
            }
            2 => {
                let i = rng.below(out.len() + 1);
                out.insert(i, rng.byte());
            }
            3 if out.len() > 1 => {
                let i = rng.below(out.len());
                out.remove(i);
            }
            4 => {
                let n = rng.below(32);
                for _ in 0..n {
                    out.push(rng.byte());
                }
            }
            _ if out.len() > 1 => {
                let i = rng.below(out.len());
                let j = rng.below(out.len());
                out.swap(i, j);
            }
            _ => {}
        }
        if out.len() > MAX_MUTANT_BYTES {
            out.truncate(MAX_MUTANT_BYTES);
        }
    }
    out
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn iterations() -> usize {
    // Enough coverage to catch panics in every mutant shape while keeping the gate fast.
    std::env::var("LEANGET_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(2_000)
}

#[test]
fn filename_parsers_survive_mutated_disposition_and_url_corpus() {
    let seeds: &[&[u8]] = &[
        b"attachment; filename=\"report.pdf\"",
        b"attachment; filename*=UTF-8''%E2%9C%93%20report.txt",
        b"inline; filename=\"a b;c=d.pdf\"; filename*=UTF-8''%FF%FE.bin",
        b"attachment; filename=\"CON.txt\"; filename*=iso-8859-1''%E4%F6%FC.zip",
        b"attachment; filename=unquoted-name.tar.gz; size=42",
        b"attachment; filename*=utf-8''..%2F..%2Fescape%00.exe",
        b"attachment; filename=\"; filename*=UTF-8''%25%32%35%33%44.bin",
    ];
    let urls = [
        "https://example.com/a/b.bin?x=1",
        "https://example.com/%E2%9C%93/report.pdf",
        "not a url",
    ];
    let mut rng = Rng::new(0x038F_11E5);
    for i in 0..iterations() {
        let seed = seeds[i % seeds.len()];
        let mutant = mutate(&mut rng, seed);
        let text = lossy(&mutant);
        let chosen_url = urls[i % urls.len()];
        let hint = (i % 3 == 0).then_some("hint.bin");
        let resolved =
            resolve_filename(Some(&text), url::Url::parse(chosen_url).ok().as_ref(), hint);
        assert!(
            !resolved.is_empty(),
            "resolve_filename returned an empty name for {text:?}"
        );
        let sanitized = sanitize_windows_filename(&text);
        assert!(
            !sanitized.is_empty(),
            "sanitizer returned empty for {text:?}"
        );
        assert!(
            !sanitized.contains(['/', '\\', ':']),
            "sanitizer kept a path/stream separator for {text:?}: {sanitized:?}"
        );
    }
}

fn minimal_eocd(cd_size: u32, cd_offset: u32, comment_len: u16) -> Vec<u8> {
    let mut bytes = vec![0u8; 22];
    bytes[0..4].copy_from_slice(b"PK\x05\x06");
    bytes[12..16].copy_from_slice(&cd_size.to_le_bytes());
    bytes[16..20].copy_from_slice(&cd_offset.to_le_bytes());
    bytes[20..22].copy_from_slice(&comment_len.to_le_bytes());
    bytes
}

fn minimal_cd_entry(name: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0u8; 46];
    bytes[0..4].copy_from_slice(b"PK\x01\x02");
    bytes[4..6].copy_from_slice(&20u16.to_le_bytes()); // version made by
    bytes[6..8].copy_from_slice(&20u16.to_le_bytes()); // version needed
    bytes[10..12].copy_from_slice(&0u16.to_le_bytes()); // method: stored
    bytes[20..24].copy_from_slice(&5u32.to_le_bytes()); // compressed size
    bytes[24..28].copy_from_slice(&5u32.to_le_bytes()); // uncompressed size
    bytes[28..30].copy_from_slice(&(name.len() as u16).to_le_bytes());
    bytes.extend_from_slice(name);
    bytes
}

fn minimal_local_header(name: &[u8], extra: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0u8; 30];
    bytes[0..4].copy_from_slice(b"PK\x03\x04");
    bytes[26..28].copy_from_slice(&(name.len() as u16).to_le_bytes());
    bytes[28..30].copy_from_slice(&(extra.len() as u16).to_le_bytes());
    bytes.extend_from_slice(name);
    bytes.extend_from_slice(extra);
    bytes
}

#[test]
fn remote_zip_parsers_survive_mutated_central_directory_corpus() {
    let cd_entry = minimal_cd_entry(b"a.txt");
    let mut cd_entry_zip64 = minimal_cd_entry(b"z64.bin");
    cd_entry_zip64[20..24].copy_from_slice(&u32::MAX.to_le_bytes()); // compressed size sentinel
    cd_entry_zip64[24..28].copy_from_slice(&u32::MAX.to_le_bytes()); // uncompressed size sentinel
    cd_entry_zip64[42..46].copy_from_slice(&u32::MAX.to_le_bytes()); // local header offset sentinel
    let mut zip64_extra = Vec::with_capacity(28);
    zip64_extra.extend_from_slice(&0x0001u16.to_le_bytes()); // ZIP64 extra field tag
    zip64_extra.extend_from_slice(&24u16.to_le_bytes()); // 3 * u64 payload
    zip64_extra.extend_from_slice(&4096u64.to_le_bytes()); // uncompressed size
    zip64_extra.extend_from_slice(&1024u64.to_le_bytes()); // compressed size
    zip64_extra.extend_from_slice(&8192u64.to_le_bytes()); // local header offset
    cd_entry_zip64[30..32].copy_from_slice(&(zip64_extra.len() as u16).to_le_bytes());
    cd_entry_zip64.extend_from_slice(&zip64_extra);
    let cd_seeds = [cd_entry.clone(), cd_entry_zip64];
    let eocd_seeds: Vec<Vec<u8>> = vec![
        minimal_eocd(cd_entry.len() as u32, 0, 0),
        minimal_eocd(0, 0, 0),
        // ZIP64 locator directly before EOCD, with a trailing comment.
        {
            let mut bytes = vec![0u8; 56];
            bytes[0..4].copy_from_slice(b"PK\x06\x06");
            bytes[40..48].copy_from_slice(&(cd_entry.len() as u64).to_le_bytes());
            let mut locator = vec![0u8; 20];
            locator[0..4].copy_from_slice(b"PK\x06\x07");
            locator[8..16].copy_from_slice(&0u64.to_le_bytes());
            bytes.extend_from_slice(&locator);
            bytes.extend_from_slice(&minimal_eocd(u32::MAX, u32::MAX, 0));
            bytes.extend_from_slice(b"comment");
            bytes
        },
    ];
    let mut rng = Rng::new(0xC0FF_EE38);
    for i in 0..iterations() {
        let seed = &eocd_seeds[i % eocd_seeds.len()];
        let mutant = mutate(&mut rng, seed);
        let tail_offset = (i % 5) as u64;
        let _ = parse_central_dir_bounds(&mutant, tail_offset);

        let cd_mutant = mutate(&mut rng, &cd_seeds[i % cd_seeds.len()]);
        let _ = parse_entries_from_central_dir(&cd_mutant);

        let name = lossy(&mutate(&mut rng, b"a.txt"));
        let local_mutant = mutate(&mut rng, &minimal_local_header(b"a.txt", b""));
        let _ = local_payload_offset(&local_mutant, &name);
    }
}

#[test]
fn log_redaction_survives_mutated_url_corpus() {
    let seeds: &[&[u8]] = &[
        b"https://user:pass@example.com/dl/file.bin?token=SECRET&sig=XYZ",
        b"failed: GET https://cdn.example.com/x?%2574oken%253Dhidden%2526sig%253D1",
        b"https://example.com/a?X-Amz-Credential=AKIA%2F2026&X-Amz-Signature=deadbeef",
        b"cookie: sessionid=abc123; access_token=zzz; hdnea=long-value",
        b"plain message without query string",
    ];
    let mut rng = Rng::new(0x0038_FA11);
    for i in 0..iterations() {
        let seed = seeds[i % seeds.len()];
        let mutant = mutate(&mut rng, seed);
        let text = lossy(&mutant);
        let redacted = redact_log_text(&text);
        // The redactor must never panic and must stay a single-line/printable log value.
        assert!(
            !redacted.contains('\0'),
            "redacted output kept a NUL byte: {redacted:?}"
        );
    }
}

#[test]
fn ipc_framing_and_json_decoders_survive_mutated_corpus() {
    let request_seeds: &[&[u8]] = &[
        br#"{"cmd":"ping"}"#,
        br#"{"cmd":"add_download","v":1,"url":"https://example.com/a.zip"}"#,
        br#"{"cmd":"add_batch","items":[{"url":"https://example.com/a"},{"url":"https://example.com/b"}]}"#,
        br#"{"cmd":"show_main","v":0}"#,
    ];
    let response_seeds: &[&[u8]] = &[
        br#"{"ok":true}"#,
        br#"{"ok":false,"error":"invalid command JSON","protocol":1}"#,
        br#"{"ok":true,"protocol":1,"app_version":"0.1.8"}"#,
    ];
    let mut rng = Rng::new(0x01FC_F380);
    for i in 0..iterations() {
        let req = mutate(&mut rng, request_seeds[i % request_seeds.len()]);
        let req_line = lossy(&req);
        let _ = decode_request(&req_line);

        let resp = mutate(&mut rng, response_seeds[i % response_seeds.len()]);
        let resp_line = lossy(&resp);
        let _ = validate_pipe_response_line(&format!("{resp_line}\n"));
        let _ = validate_pipe_response_line(&resp_line);
    }
}
