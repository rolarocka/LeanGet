# Third-Party Notices

LeanGet (`leanget` and `leanget-host`) is licensed under the **GNU General Public License v3.0** (`GPL-3.0-only`). See [LICENSE](LICENSE) for the full license text.

This document lists the third-party software components resolved in `Cargo.lock` (`cargo metadata --filter-platform x86_64-pc-windows-msvc`) together with their declared SPDX license expressions and upstream repositories. Package counts are intentionally not stated here: they change with every lockfile update and previously went stale unnoticed.

_`THIRD_PARTY_LICENSES.txt` is regenerated from `Cargo.lock` by `packaging/gen-third-party-licenses.js` and checked for freshness in CI and by `go-live-check.ps1`; this overview table is hand-maintained and may lag a lockfile change — the generated file is authoritative._

**Full license and copyright texts** of every crate that is compiled into `leanget.exe` / `leanget-host.exe` are reproduced in [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt). The same text is embedded in `leanget.exe` and can be opened from **Settings → About → Third-party licenses**, so a standalone executable always carries its notices. Regenerate it with [packaging/gen-third-party-licenses.js](packaging/gen-third-party-licenses.js) whenever `Cargo.lock` changes.

## 1. Direct Rust Dependencies (`Cargo.toml`)

| Crate | Version | License | Repository |
|---|---|---|---|
| `bytes` *(direct dependency; also transitive via `reqwest`)* | `1.12.2` | `MIT` | <https://github.com/tokio-rs/bytes> |
| `embed-resource` *(build)* | `3.0.12` | `MIT` | <https://github.com/nabijaczleweli/rust-embed-resource> |
| `flate2` | `1.1.11` | `MIT OR Apache-2.0` | <https://github.com/rust-lang/flate2-rs> |
| `futures-util` | `0.3.34` | `MIT OR Apache-2.0` | <https://github.com/rust-lang/futures-rs> |
| `gpui` | `0.2.2` | `Apache-2.0` | <https://github.com/zed-industries/zed> |
| `raw-window-handle` | `0.6.2` | `MIT OR Apache-2.0 OR Zlib` | <https://github.com/rust-windowing/raw-window-handle> |
| `reqwest` | `0.12.28` | `MIT OR Apache-2.0` | <https://github.com/seanmonstar/reqwest> |
| `ring` | `0.17.14` | `Apache-2.0 AND ISC` | <https://github.com/briansmith/ring> |
| `serde` | `1.0.230` | `MIT OR Apache-2.0` | <https://github.com/serde-rs/serde> |
| `serde_json` | `1.0.157` | `MIT OR Apache-2.0` | <https://github.com/serde-rs/json> |
| `sha2` | `0.10.9` | `MIT OR Apache-2.0` | <https://github.com/RustCrypto/hashes> |
| `tar` | `0.4.46` | `MIT OR Apache-2.0` | <https://github.com/composefs/tar-rs> |
| `thiserror` | `2.0.21` | `MIT OR Apache-2.0` | <https://github.com/dtolnay/thiserror> |
| `tokio` | `1.54.1` | `MIT` | <https://github.com/tokio-rs/tokio> |
| `toml` | `0.8.23` | `MIT OR Apache-2.0` | <https://github.com/toml-rs/toml> |
| `url` | `2.5.9` | `MIT OR Apache-2.0` | <https://github.com/servo/rust-url> |
| `velopack` | `1.2.161` | `MIT` | <https://github.com/velopack/velopack> |
| `windows` | `0.61.3` | `MIT OR Apache-2.0` | <https://github.com/microsoft/windows-rs> |
| `zip` | `9.9.0` | `MIT` | <https://github.com/zip-rs/zip2.git> |

Note: `leanget-host` (`src/bin/leanget_host.rs`) uses only `std` plus the `windows` crate (Win32 pipe-server identity check); its JSON framing is hand-written. Both executables are linked with `/DEPENDENTLOADFLAG:0x800` (`build.rs`), which adds no third-party component.

## 2. Transitive Rust Crate License Summary (`Cargo.lock`, Windows build graph)

All resolved crates in the dependency graph carry licenses that are compatible with `GPL-3.0-only` (permissive licenses, Apache-2.0 which is one-way compatible with GPLv3, and MPL-2.0). The license families present are:

- `MIT`, `Apache-2.0`, and the dual form `MIT OR Apache-2.0` (the large majority; `gpui 0.2.2` is `Apache-2.0`)
- `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `0BSD`, `Unlicense`, `CC0-1.0`, `MIT-0`, `BSL-1.0`
- `Unicode-3.0` (ICU4X crates) and `CDLA-Permissive-2.0` (`webpki-roots`, the Mozilla root certificate data used for TLS)
- `Apache-2.0 WITH LLVM-exception`
- `MPL-2.0` (file-level copyleft, see below)
- Multi-licensed crates that offer a choice: for example `ryu` (`Apache-2.0 OR BSL-1.0`), `memchr` (`Unlicense OR MIT`) or `constant_time_eq` / `dunce` (`CC0-1.0 OR MIT-0 OR Apache-2.0`), each used under a permissive option. (`r-efi`, the only `LGPL-2.1-or-later` entry in `Cargo.lock`, belongs to UEFI targets and is **not** in the Windows build graph.)

Notice on file-level copyleft dependencies:
- **Mozilla Public License 2.0 (`MPL-2.0`)**: `cbindgen 0.28.0`, `dwrote 0.11.5` and `option-ext 0.2.0` appear in `Cargo.lock`, but none of them is compiled into the Windows binaries (they belong to other target platforms of the GPUI dependency graph). Should one of them enter the Windows build, its source files stay under `MPL-2.0` while LeanGet as a larger work is distributed under `GPL-3.0-only` (compatible under MPL-2.0 Section 3.3).
- **No GPL/LGPL-only or proprietary crate** is part of the Windows build (checked with `cargo metadata --filter-platform x86_64-pc-windows-msvc`, 2026-12-02).

Crates without a license file in their package (for example `velopack`, `taffy`, `lyon`) are listed at the end of [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt) with their declared license, their package authors as copyright holders, and the license text for that declared license (MIT, or Apache-2.0 for the Apache-only crates `stacksafe` / `stacksafe-macro`).

Note on `zune-inflate 0.2.54` (`MIT OR Apache-2.0 OR Zlib`, via `zune-jpeg`): its crate package ships no license file and no authors field, so `THIRD_PARTY_LICENSES.txt` lists it without a copyright holder (the generator prints holders only from a bundled license/copyright file or declared authors). Upstream is the zune-image project (github.com/etemesi254/zune-image); its sibling crates `zune-core` / `zune-jpeg` carry "Copyright (c) zune-image developers" in their bundled license files, which is the holder name for the zune-image project.

To inspect the exact resolved list locally at any time, run:

```powershell
cargo metadata --format-version 1 | ConvertFrom-Json | Select-Object -ExpandProperty packages | Select-Object name, version, license, repository
```

## 3. Chromium Extension (`extension/`) & Windows Platform Components

- **Browser Extension (`extension/`)**: Written with zero external JavaScript or CSS libraries; relies strictly on standard Chromium Manifest V3 WebExtension APIs.
- **Velopack installer runtime**: `LeanGet.App-win-Setup.exe` and the installed `Update.exe` come from the Velopack project (`vpk` 1.2.161, `MIT`, <https://github.com/velopack/velopack>). They are only part of the installer package, not of the portable ZIP.
- **Icons**: the UI icons in `resources/icons/*.svg` are simple hand-written SVG paths made for LeanGet. The app icon (`resources/icons/app-icon.svg`, `extension/icons/icon-16.png`, `icon-48.png`, `icon-128.png`, `resources/leanget.ico`) is original LeanGet artwork: the SVG master was hand-written for LeanGet on 2026-12-11 and the PNGs/ICO are generated from it by `packaging/gen_app_icons.py` (stdlib-only, no external assets). The two colors (`#0a0c10` background, `#38bdf8` arrow) were carried over from the previous icon, whose provenance was undocumented (LG-035); the redraw replaces those binaries so nothing undocumented ships to a store.
- **Windows Runtime & SDK**: Dynamically links against standard Windows 11 system libraries (Win32 User/Shell/COM/Registry/Power/Shutdown/DWM, Direct3D 11 / DirectWrite) provided by Microsoft Windows.
