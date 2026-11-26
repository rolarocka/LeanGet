# Third-Party Notices

LeanGet (`leanget` and `leanget-host`) is licensed under the **GNU General Public License v3.0** (`GPL-3.0-only`). See [LICENSE](LICENSE) for the full license text.

This document lists the third-party software components resolved in `Cargo.lock` (`cargo metadata`, 617 packages total across all targets and build dependencies) together with their declared SPDX license expressions and upstream repositories.

## 1. Direct Rust Dependencies (`Cargo.toml`)

| Crate | Version | License | Repository |
|---|---|---|---|
| `embed-resource` *(build)* | `3.0.12` | `MIT` | <https://github.com/nabijaczleweli/rust-embed-resource> |
| `flate2` | `1.1.11` | `MIT OR Apache-2.0` | <https://github.com/rust-lang/flate2-rs> |
| `futures-util` | `0.3.34` | `MIT OR Apache-2.0` | <https://github.com/rust-lang/futures-rs> |
| `gpui` | `0.2.2` | `Apache-2.0` | <https://github.com/zed-industries/zed> |
| `raw-window-handle` | `0.6.2` | `MIT OR Apache-2.0 OR Zlib` | <https://github.com/rust-windowing/raw-window-handle> |
| `reqwest` | `0.12.28` | `MIT OR Apache-2.0` | <https://github.com/seanmonstar/reqwest> |
| `serde` | `1.0.229` | `MIT OR Apache-2.0` | <https://github.com/serde-rs/serde> |
| `serde_json` | `1.0.154` | `MIT OR Apache-2.0` | <https://github.com/serde-rs/json> |
| `sha2` | `0.10.9` | `MIT OR Apache-2.0` | <https://github.com/RustCrypto/hashes> |
| `tar` | `0.4.46` | `MIT OR Apache-2.0` | <https://github.com/composefs/tar-rs> |
| `thiserror` | `2.0.21` | `MIT OR Apache-2.0` | <https://github.com/dtolnay/thiserror> |
| `tokio` | `1.54.1` | `MIT` | <https://github.com/tokio-rs/tokio> |
| `toml` | `0.8.23` | `MIT OR Apache-2.0` | <https://github.com/toml-rs/toml> |
| `url` | `2.5.9` | `MIT OR Apache-2.0` | <https://github.com/servo/rust-url> |
| `windows` | `0.61.3` | `MIT OR Apache-2.0` | <https://github.com/microsoft/windows-rs> |
| `zip` | `2.6.1` | `MIT` | <https://github.com/zip-rs/zip2.git> |

Note: `leanget-host` (`src/bin/leanget_host.rs`) compiles with zero third-party crate dependencies at runtime logic level beyond workspace linkage (`std` Win32/JSON framing).

## 2. Transitive Rust Crate License Summary (`Cargo.lock`, 617 Packages)

All resolved crates in the dependency graph carry GPLv3-compatible licenses:

| License Expression | Package Count |
|---|---:|
| `MIT OR Apache-2.0` / `Apache-2.0 OR MIT` / slash variants | 399 |
| `MIT` | 112 |
| `Apache-2.0` *(including `gpui 0.2.2`)* | 19 |
| `Unicode-3.0` *(ICU4X crates)* | 18 |
| `BSD-3-Clause` / `BSD-2-Clause` *(e.g. `tiny-skia`, `subtle`, `zerocopy`, `encoding_rs`)* | 20 |
| `MIT OR Apache-2.0 OR Zlib` / `Zlib` *(e.g. `miniz_oxide`, `zlib-rs`, `bytemuck`, `foldhash`, `slotmap`)* | 17 |
| `Unlicense OR MIT` | 9 |
| `Apache-2.0 WITH LLVM-exception` *(standalone or `OR MIT/Apache-2.0`)* | 8 |
| `ISC` / `Apache-2.0 OR ISC OR MIT` / `Apache-2.0 AND ISC` *(e.g. `ring`, `rustls`, `rustls-webpki`, `libloading`, `untrusted`)* | 9 |
| `MPL-2.0` *(`cbindgen 0.28.0`, `dwrote 0.11.5`, `option-ext 0.2.0`)* | 3 |
| `CC0-1.0` *(standalone or `OR Apache-2.0` / `OR MIT-0 OR Apache-2.0`)* | 3 |
| `MIT OR Apache-2.0 OR LGPL-2.1-or-later` *(`r-efi 5.3.0`, `r-efi 6.0.0`)* | 2 |
| `0BSD OR MIT OR Apache-2.0` *(`adler2 2.0.1`)* | 1 |
| `Apache-2.0 OR BSL-1.0` *(`ryu 1.0.23`)* | 1 |
| `(MIT OR Apache-2.0) AND NCSA` *(`libfuzzer-sys 0.4.13`)* | 1 |
| `CDLA-Permissive-2.0` *(`webpki-roots 1.0.12`)* | 1 |

Notice on file-level copyleft dependencies:
- **Mozilla Public License 2.0 (`MPL-2.0`)**: `cbindgen 0.28.0` (build), `dwrote 0.11.5`, `option-ext 0.2.0`. Source files of those crates remain subject to `MPL-2.0`, while LeanGet as a larger work is distributed under `GPL-3.0-only` (compatible under MPL-2.0 Section 3.3).

To inspect the exact resolved list locally at any time, run:

```powershell
cargo metadata --format-version 1 | ConvertFrom-Json | Select-Object -ExpandProperty packages | Select-Object name, version, license, repository
```

## 3. Chromium Extension (`extension/`) & Windows Platform Components

- **Browser Extension (`extension/`)**: Written with zero external JavaScript or CSS libraries; relies strictly on standard Chromium Manifest V3 WebExtension APIs.
- **Windows Runtime & SDK**: Dynamically links against standard Windows 11 system libraries (Win32 User/Shell/COM/Registry/Power/Shutdown/DWM, Direct3D 11 / DirectWrite) provided by Microsoft Windows.
