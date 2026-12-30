# Contributing

LeanGet is licensed under GPL-3.0-only; contributions are accepted
under the same license (inbound = outbound). There is no CLA.

## Build and test

Windows 11 (x64), stable Rust (Edition 2024, MSVC target), Windows
10/11 SDK. Details in README.md, "Building from source".

Before opening a pull request:

```powershell
cargo clippy --all-targets -- -D warnings
cargo test
Get-ChildItem extension\*.test.js | % { node $_ }   # 10 extension suites (+ 2 packaging suites = 12 Node suites)
scripts\verify.ps1
```

Never run the `target\release` exe directly for a smoke test — it
would rewrite your real profile. Use the portable-flag smoke test
from the README.

## Scope

LeanGet stays a small, native download manager: no telemetry, no
accounts, no bundled extras, no Electron/WebView. Small, focused
changes are easiest to merge; please open an issue before larger
features so we can agree on scope first.

Contributors and coding agents: start with AGENTS.md and INDEX.md.
