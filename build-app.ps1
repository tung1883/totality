# Build the Tauri app with the GNU toolchain. binutils ld 2.40 crashes on the resource objects, so the
# link step uses the lld that ships with rustup.
param([switch]$Release)
$ErrorActionPreference = "Stop"
. "$PSScriptRoot\env.ps1"
$lld = "$env:USERPROFILE\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\gcc-ld"
$env:RUSTFLAGS = "-C link-arg=-B$lld -C link-arg=-fuse-ld=lld"
# a release must not carry the builder's folder names; the later mapping wins
if ($Release) { $env:RUSTFLAGS += " --remap-path-prefix=$env:USERPROFILE=~ --remap-path-prefix=$PSScriptRoot=totality" }
$flags = @(); if ($Release) { $flags += "--release" }
cargo build -p totality-app @flags
