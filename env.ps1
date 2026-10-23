# dot-source: . .\env.ps1  (GNU toolchain; MSVC link.exe is not installed on this machine)
$env:PATH = "C:\Program Files\Git\usr\bin;C:\mingw64\bin;" + $env:PATH
$env:RUSTUP_TOOLCHAIN = "stable-x86_64-pc-windows-gnu"
