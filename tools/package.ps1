# Build the portable bundle: dist\Totality\ (Totality.exe, WebView2Loader.dll, totality-cli.exe, integrations\, README.md, LICENSE, licenses\) and dist\Totality.zip.
# Run from the repo root:  .\tools\package.ps1      (close Totality first: "file in use")
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
Stop-Process -Name Totality -Force -ErrorAction SilentlyContinue

& "$root\build-app.ps1" -Release          # the Tauri app (links with rustup's lld)
if ($LASTEXITCODE -ne 0) { throw 'app build failed' }
cargo build --release -p totality-cli          # the console tool (totality-cli search --pipe, inspect, ls, ...)
if ($LASTEXITCODE -ne 0) { throw 'cli build failed' }

$rel = "$root\target\release"
$out = "$root\dist\Totality"
New-Item -ItemType Directory -Force $out | Out-Null
foreach ($f in 'Totality.exe', 'WebView2Loader.dll', 'totality-cli.exe') { Copy-Item "$rel\$f" "$out\$f" -Force }
Copy-Item "$root\README.md" "$out\README.md" -Force
Copy-Item "$root\LICENSE" "$out\LICENSE" -Force
New-Item -ItemType Directory -Force "$out\licenses" | Out-Null
Copy-Item "$root\app\ui\fonts\OFL-*.txt" "$out\licenses" -Force
if (Test-Path "$out\integrations") { Remove-Item "$out\integrations" -Recurse -Force }
Copy-Item "$root\integrations" "$out\integrations" -Recurse -Force
Get-ChildItem "$out\integrations" -Recurse -Include '__pycache__', '.pytest_cache' -Directory -Force | Remove-Item -Recurse -Force

$zip = "$root\dist\Totality.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path "$out\*" -DestinationPath $zip
Get-ChildItem $out -Recurse -File | Select-Object @{n = 'File'; e = { $_.FullName.Substring($out.Length + 1) } }, @{n = 'KB'; e = { [math]::Round($_.Length / 1KB) } } | Format-Table -AutoSize
"{0}  {1:N1} MB" -f $zip, ((Get-Item $zip).Length / 1MB)
