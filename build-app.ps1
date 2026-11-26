# Build the Tauri app with the GNU toolchain. binutils ld 2.40 crashes on the resource objects, so the
# link step uses the lld that ships with rustup.
param([switch]$Release)
$ErrorActionPreference = "Stop"
. "$PSScriptRoot\env.ps1"
$lld = "$env:USERPROFILE\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\gcc-ld"
$env:RUSTFLAGS = "-C link-arg=-B$lld -C link-arg=-fuse-ld=lld"
$flags = @(); if ($Release) { $flags += "--release" }
cargo build -p totality-app @flags
