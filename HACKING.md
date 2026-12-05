# Developing Totality

## What you need

- Rust with the `stable-x86_64-pc-windows-gnu` toolchain and MinGW.
- The WebView2 runtime.
- Node 18 or newer for the interface tests.

## Build and test

```powershell
.\build-app.ps1 -Release
cargo test --release --workspace --exclude totality-app
.\tools\test-ui.ps1
```

Tests that need disk images are described in
[docs/development.md](docs/development.md), together with the layout of the
code and the command line tool.
