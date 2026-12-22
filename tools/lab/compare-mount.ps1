# Makes lab disks usable by other recovery tools, read-only (Recuva needs a drive letter; DMDE can also open the .vhd as an image).
#   .\tools\lab\compare-mount.ps1 -Lab D:\lab -Disks ntfs-delete,fat32-delete   attach and give each a letter
#   .\tools\lab\compare-mount.ps1 -Lab D:\lab -Detach                           detach everything again
# Needs an administrator PowerShell. A disk is attached read-only, so no tool can change it.
param([Parameter(Mandatory)][string]$Lab, [string[]]$Disks, [switch]$Detach)
$ErrorActionPreference = "Stop"
function Run-Diskpart([string]$text) {
    $f = [IO.Path]::GetTempFileName(); Set-Content -Path $f -Value $text -Encoding ascii
    $o = & diskpart.exe /s $f 2>&1 | Out-String; Remove-Item $f; return $o
}
if ($Detach) {
    foreach ($v in Get-ChildItem $Lab -Filter *.vhd) { Run-Diskpart "select vdisk file=`"$($v.FullName)`"`ndetach vdisk`n" | Out-Null }
    "detached"; return
}
$letters = [char[]]"RSTUVWXYZJKLMNOPQ" | ForEach-Object { [string]$_ } | Where-Object { -not (Test-Path "${_}:\") }
$i = 0
foreach ($d in $Disks) {
    $vhd = Join-Path $Lab "$d.vhd"
    if (-not (Test-Path $vhd)) { "$d : no such disk (APFS images are .img: open them as an image in DMDE)"; continue }
    $l = $letters[$i++]
    Run-Diskpart "select vdisk file=`"$vhd`"`nattach vdisk readonly`nselect partition 1`nassign letter=$l noerr`n" | Out-Null
    "{0,-22} -> {1}:" -f $d, $l
}
