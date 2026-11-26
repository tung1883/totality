# Checks, with Windows' own NTFS driver, a fixed VHD that the totality-fs NTFS writer test changed.
# Needs an administrator PowerShell. Usage: .\tools\ntfs-vhd-check.ps1 -Vhd work.vhd -Manifest manifest.tsv
#   1. mounts the VHD, 2. runs chkdsk (read-only) and fsutil dirty, 3. compares every file's SHA-256 and every folder
#   with the manifest the test wrote, 4. dismounts.
param([Parameter(Mandatory)][string]$Vhd, [Parameter(Mandatory)][string]$Manifest)
$ErrorActionPreference = "Stop"
function Run-Diskpart([string]$text) {
    $f = [IO.Path]::GetTempFileName()
    Set-Content -Path $f -Value $text -Encoding ascii
    $o = & diskpart.exe /s $f 2>&1 | Out-String
    Remove-Item $f
    return $o
}
$letter = "R"
$o = Run-Diskpart "select vdisk file=`"$Vhd`"`nattach vdisk`nselect partition 1`nassign letter=$letter noerr`n"
Start-Sleep 2
if (-not (Test-Path "${letter}:\")) { Write-Host $o; throw "the VHD did not mount as ${letter}: (is this PowerShell elevated?)" }
try {
    $vol = Get-Volume -DriveLetter $letter
    $root = "${letter}:\"
    Write-Host "mounted as $root ($($vol.FileSystem), $($vol.HealthStatus))"
    Write-Host "--- chkdsk (read-only) ---"
    $out = chkdsk "$($vol.DriveLetter):" 2>&1 | Out-String
    $out.Trim() | Write-Host
    $chkOk = $LASTEXITCODE -eq 0
    Write-Host "chkdsk exit code: $LASTEXITCODE"
    Write-Host "--- fsutil dirty ---"
    fsutil dirty query "$($vol.DriveLetter):"
    Write-Host "--- files ---"
    $bad = 0; $n = 0
    foreach ($line in Get-Content $Manifest -Encoding UTF8) {
        $f = $line -split "`t"
        $p = Join-Path $root ($f[1] -replace '/', '\')
        if ($f[0] -eq 'D') {
            if (-not (Test-Path -LiteralPath $p -PathType Container)) { Write-Host "MISSING FOLDER $($f[1])"; $bad++ }
        } else {
            if (-not (Test-Path -LiteralPath $p -PathType Leaf)) { Write-Host "MISSING FILE $($f[1])"; $bad++; continue }
            $it = Get-Item -LiteralPath $p -Force
            $h = (Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash.ToLower()
            if ($it.Length -ne [int64]$f[2] -or $h -ne $f[3]) { Write-Host "DIFFERENT $($f[1]) (size $($it.Length) vs $($f[2]))"; $bad++ }
        }
        $n++
    }
    # nothing extra either
    $want = @{}; foreach ($line in Get-Content $Manifest -Encoding UTF8) { $want[(($line -split "`t")[1])] = 1 }
    $extra = Get-ChildItem -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue | Where-Object { $_.FullName -notmatch 'System Volume Information' } | ForEach-Object { $_.FullName.Substring($root.Length) -replace '\\', '/' } | Where-Object { -not $want.ContainsKey($_) }
    foreach ($x in $extra) { Write-Host "EXTRA $x"; $bad++ }
    Write-Host "checked $n manifest entries, $bad problem(s)"
    if ($bad -eq 0 -and $chkOk) { Write-Host "RESULT: PASS" } else { Write-Host "RESULT: FAIL" }
} finally {
    Run-Diskpart "select vdisk file=`"$Vhd`"`ndetach vdisk`n" | Out-Null
}
