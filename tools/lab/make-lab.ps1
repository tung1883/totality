# Makes a virtual disk with known files and one kind of damage, for testing recovery tools. Needs an administrator PowerShell.
#   .\tools\lab\make-lab.ps1 -Out D:\lab -Name ntfs-delete -Fs ntfs -SizeMB 256 -Scenario delete-files
# Writes into -Out: <Name>.vhd (fixed VHD: the raw disk followed by a 512-byte footer), <Name>.manifest.tsv (every file the
# disk held before the damage: F|D, path, size, sha256, the same layout as ntfs-vhd-check.ps1) and <Name>.deleted.tsv
# (the files that were removed). The disk is detached at the end; nothing else on this PC is touched.
# Scenarios: delete-files (a share of the files), delete-folder (one whole top folder), delete-fragmented (the two big
# files that were written in turns, so they lie in pieces), delete-one-fragmented (only the first of those two: its pieces lie
# between the live pieces of the other), delete-then-write (delete a share of the files, then fill most
# of the free space with new files, so some of the deleted data is overwritten), quick-format (Windows tells a virtual disk to forget the old
# data, so everything is zeros afterwards), quick-format-sim (what a quick format does to a real disk: a fresh file
# system's metadata is written over the old disk and the old data stays where it was).
param(
    [Parameter(Mandatory)][string]$Out,
    [Parameter(Mandatory)][string]$Name,
    [ValidateSet("ntfs", "fat32", "exfat")][string]$Fs = "ntfs",
    [int]$SizeMB = 256,
    [int]$Seed = 1,
    [ValidateSet("delete-files", "delete-compressed", "streams-and-slack", "delete-folder", "delete-fragmented", "delete-one-fragmented", "delete-then-write", "quick-format", "quick-format-sim")][string]$Scenario = "delete-files",
    [int]$DeletePercent = 30,
    [int]$FillPercent = 40,
    # size of the pieces the two big files are written in turns; small pieces shatter them (NTFS then needs an attribute list)
    [int]$ChunkKB = 64,
    # first fill the disk with small files and delete every other one, so a big file written afterwards must use the holes
    [switch]$Holes
)
$ErrorActionPreference = "Stop"
if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole("Administrators")) { throw "run this in an elevated PowerShell" }

function Run-Diskpart([string]$text) {
    $f = [IO.Path]::GetTempFileName()
    Set-Content -Path $f -Value $text -Encoding ascii
    $o = & diskpart.exe /s $f 2>&1 | Out-String
    Remove-Item $f
    return $o
}

New-Item -ItemType Directory -Force $Out | Out-Null
$vhd = Join-Path $Out "$Name.vhd"
if (Test-Path $vhd) { throw "$vhd already exists; not overwriting it" }
$letter = ("Z", "Y", "X", "W", "V", "U", "T") | Where-Object { -not (Test-Path "${_}:\") } | Select-Object -First 1
if (-not $letter) { throw "no free drive letter" }
$label = "LAB"
$fsName = @{ ntfs = "ntfs"; fat32 = "fat32"; exfat = "exfat" }[$Fs]

$o = Run-Diskpart @"
create vdisk file="$vhd" maximum=$SizeMB type=fixed
select vdisk file="$vhd"
attach vdisk
convert gpt
create partition primary
format fs=$fsName quick label=$label
assign letter=$letter
"@
Start-Sleep 2
$root = "${letter}:\"
if (-not (Test-Path $root)) { Write-Host $o; throw "the new disk did not mount as ${letter}:" }

$rng = [Random]::new($Seed)
$sha = [Security.Cryptography.SHA256]::Create()
$manifest = [Collections.Generic.List[string]]::new()
$files = [Collections.Generic.List[object]]::new()
$total = [int64]0
$limit = [int64]$SizeMB * 1MB * $FillPercent / 100

function Hex([byte[]]$b) { ([BitConverter]::ToString($b) -replace '-', '').ToLower() }
function Add-File([string]$rel, [byte[]]$data) {
    $p = Join-Path $root ($rel -replace '/', '\')
    New-Item -ItemType Directory -Force (Split-Path $p) | Out-Null
    [IO.File]::WriteAllBytes($p, $data)
    $files.Add([pscustomobject]@{ Path = $rel; Size = $data.Length; Hash = (Hex $sha.ComputeHash($data)) })
    $script:total += $data.Length
}


Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.IO.Compression
function New-Noise([int]$n) { $b = New-Object byte[] $n; $rng.NextBytes($b); return $b }
function New-Image([int]$size, $format) {
    $w = [Math]::Max(16, [int][Math]::Sqrt($size * 0.9)); $h = [Math]::Max(12, [int]($w * 3 / 4))
    $bmp = [Drawing.Bitmap]::new($w, $h, [Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $rect = [Drawing.Rectangle]::new(0, 0, $w, $h)
    $d = $bmp.LockBits($rect, [Drawing.Imaging.ImageLockMode]::WriteOnly, $bmp.PixelFormat)
    $raw = New-Noise ([Math]::Abs($d.Stride) * $h)
    [Runtime.InteropServices.Marshal]::Copy($raw, 0, $d.Scan0, $raw.Length)
    $bmp.UnlockBits($d)
    $ms = [IO.MemoryStream]::new(); $bmp.Save($ms, $format); $bmp.Dispose()
    return $ms.ToArray()
}
function New-Zip([int]$size, [string[]]$names) {
    $ms = [IO.MemoryStream]::new()
    $zip = [IO.Compression.ZipArchive]::new($ms, [IO.Compression.ZipArchiveMode]::Create, $true)
    $each = [Math]::Max(64, [int]($size / $names.Count))
    foreach ($n in $names) {
        $e = $zip.CreateEntry($n, [IO.Compression.CompressionLevel]::Optimal)
        $st = $e.Open(); $bytes = New-Noise $each; $st.Write($bytes, 0, $bytes.Length); $st.Close()
    }
    $zip.Dispose(); return $ms.ToArray()
}
function New-Text([int]$size) {
    $sb = [Text.StringBuilder]::new()
    $words = "alpha", "beta", "gamma", "delta", "report", "budget", "meeting", "notes", "draft", "final"
    while ($sb.Length -lt $size) { [void]$sb.Append($words[$rng.Next($words.Count)]).Append(' '); if ($rng.Next(12) -eq 0) { [void]$sb.Append("`n") } }
    return [Text.Encoding]::ASCII.GetBytes($sb.ToString().Substring(0, $size))
}
function New-Pdf([int]$size) {
    $body = New-Text ([Math]::Max(100, $size - 200))
    $head = [Text.Encoding]::ASCII.GetBytes("%PDF-1.4`n1 0 obj << /Length $($body.Length) >> stream`n")
    $tail = [Text.Encoding]::ASCII.GetBytes("`nendstream endobj`ntrailer << /Root 1 0 R >>`n%%EOF`n")
    return $head + $body + $tail
}
function New-Content([string]$ext, [int]$size) {
    switch ($ext) {
        "jpg"  { return New-Image $size ([Drawing.Imaging.ImageFormat]::Jpeg) }
        "png"  { return New-Image ([int]($size / 2)) ([Drawing.Imaging.ImageFormat]::Png) }
        "zip"  { return New-Zip $size @("a.bin", "b.bin") }
        "docx" { return New-Zip $size @("word/document.xml", "word/styles.xml", "[Content_Types].xml") }
        "txt"  { return New-Text $size }
        "pdf"  { return New-Pdf $size }
        default { return New-Noise $size }
    }
}

try {
    $tops = "docs", "photos", "work", "archive", "mixed"
    $dirs = @()
    foreach ($t in $tops) { foreach ($s in "", "a", "b/c") { $dirs += (@($t, $s) | Where-Object { $_ }) -join "/" } }
    # two big files written in turns, so the file system has to place them in pieces
    if ($Holes) {
        $small = New-Object byte[] 4096
        New-Item -ItemType Directory -Force (Join-Path $root "holes") | Out-Null
        for ($k = 0; $k -lt 3600; $k++) { $rng.NextBytes($small); $hp = Join-Path $root ("holes\h{0:D4}.bin" -f $k); [IO.File]::WriteAllBytes($hp, $small); if ($k % 2 -eq 1) { Remove-Item -LiteralPath $hp } else { $files.Add([pscustomobject]@{ Path = ("holes/h{0:D4}.bin" -f $k); Size = 4096; Hash = (Hex $sha.ComputeHash($small)) }); $script:total += 4096 } }
    }
    $a = [IO.MemoryStream]::new(); $b = [IO.MemoryStream]::new()
    $chunk = New-Object byte[] 65536
    $per = $ChunkKB * 1024
    for ($i = 0; $i -lt 96; $i++) { $rng.NextBytes($chunk); $a.Write($chunk, 0, $chunk.Length); $rng.NextBytes($chunk); $b.Write($chunk, 0, $chunk.Length) }
    $fa = [IO.File]::Create((Join-Path $root "archive_a.bin")); $fb = [IO.File]::Create((Join-Path $root "archive_b.bin"))
    $da = $a.ToArray(); $db = $b.ToArray()
    for ($i = 0; $i -lt $da.Length; $i += $per) { $n = [Math]::Min($per, $da.Length - $i); $fa.Write($da, $i, $n); $fa.Flush(); $fb.Write($db, $i, $n); $fb.Flush() }
    $fa.Close(); $fb.Close()
    $files.Add([pscustomobject]@{ Path = "archive_a.bin"; Size = $da.Length; Hash = (Hex $sha.ComputeHash($da)) })
    $files.Add([pscustomobject]@{ Path = "archive_b.bin"; Size = $db.Length; Hash = (Hex $sha.ComputeHash($db)) })
    $total += $da.Length + $db.Length

    $i = 0
    while ($total -lt $limit) {
        $i++
        $dir = $dirs[$rng.Next($dirs.Count)]
        $kind = $rng.Next(100)
        $size = if ($kind -lt 60) { $rng.Next(200, 65536) } elseif ($kind -lt 90) { $rng.Next(65536, 2MB) } else { $rng.Next(2MB, 6MB) }
        $ext = ("txt", "jpg", "png", "dat", "zip", "docx", "pdf")[$rng.Next(7)]
        $data = New-Content $ext $size
        Add-File "$dir/file_$('{0:D4}' -f $i).$ext" $data
    }

    foreach ($f in $files) { $manifest.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)") }
    $folders = [Collections.Generic.SortedSet[string]]::new()
    foreach ($f in $files) {
        $parts = $f.Path -split '/'
        for ($k = 1; $k -lt $parts.Count; $k++) { [void]$folders.Add(($parts[0..($k - 1)] -join '/')) }
    }
    foreach ($d in $folders) { $manifest.Add("D`t$d`t0`t") }
    Write-VolumeCache -DriveLetter $letter

    $deleted = [Collections.Generic.List[string]]::new()
    switch ($Scenario) {
        "delete-files" {
            foreach ($f in $files) {
                if ($rng.Next(100) -lt $DeletePercent) {
                    Remove-Item -LiteralPath (Join-Path $root ($f.Path -replace '/', '\')) -Force
                    $deleted.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)")
                }
            }
        }
        "delete-compressed" {
            # NTFS only: compress every file (compact /c rewrites each one as LZNT1 units), then delete some. The manifest hashes are of the
            # uncompressed bytes, so a recovered file is right only if the units were decompressed correctly.
            if ($Fs -ne "ntfs") { throw "delete-compressed needs -Fs ntfs" }
            & compact.exe /c /s:"$root" /i /q | Out-Null
            Write-VolumeCache -DriveLetter $letter
            foreach ($f in $files) {
                if ($rng.Next(100) -lt $DeletePercent) {
                    Remove-Item -LiteralPath (Join-Path $root ($f.Path -replace '/', '\')) -Force
                    $deleted.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)")
                }
            }
        }
        "streams-and-slack" {
            # NTFS only.
            if ($Fs -ne "ntfs") { throw "streams-and-slack needs -Fs ntfs" }
            # slack: 300 files with long names in one folder (its index no longer fits in the file record), 200 deleted, then 150 new files
            # that take over the freed file records
            New-Item -ItemType Directory -Force (Join-Path $root "many"), (Join-Path $root "churn") | Out-Null
            $made = @()
            for ($i = 0; $i -lt 300; $i++) {
                $rel = "many/an_entry_with_a_fairly_long_name_{0:D4}.txt" -f $i
                $data = New-Text (200 + $rng.Next(200))
                [IO.File]::WriteAllBytes((Join-Path $root ($rel -replace '/', '\')), $data)
                $made += [pscustomobject]@{ Path = $rel; Size = $data.Length; Hash = (Hex $sha.ComputeHash($data)) }
            }
            Write-VolumeCache -DriveLetter $letter
            foreach ($m in $made) {
                $manifest.Add("F`t$($m.Path)`t$($m.Size)`t$($m.Hash)")
                if ($rng.Next(100) -lt 67) {
                    Remove-Item -LiteralPath (Join-Path $root ($m.Path -replace '/', '\')) -Force
                    $deleted.Add("F`t$($m.Path)`t$($m.Size)`t$($m.Hash)")
                }
            }
            for ($i = 0; $i -lt 150; $i++) {
                $rel = "churn/new_file_{0:D4}.txt" -f $i
                $data = New-Text (200 + $rng.Next(200))
                [IO.File]::WriteAllBytes((Join-Path $root ($rel -replace '/', '\')), $data)
                $manifest.Add("F`t$rel`t$($data.Length)`t$(Hex $sha.ComputeHash($data))")
            }
            $manifest.Add("D`tmany`t0`t"); $manifest.Add("D`tchurn`t0`t")
            # Streams: S, path, stream, size, sha256 of the bytes, deleted (1 when the file that holds it was deleted). Done after the new files
            # below, so the records of the files deleted here are not taken over.
            $streams = [Collections.Generic.List[string]]::new()
            $toDelete = @()
            $k = 0
            foreach ($f in @($files)) {
                if ($f.Path -like "archive_*") { continue }
                $k++; if ($k % 4 -ne 0) { continue }
                $p = Join-Path $root ($f.Path -replace '/', '\')
                $gone = ($k % 12 -eq 0)
                foreach ($s in @(@("note", 80), @("blob", (20000 + $rng.Next(30000))))) {
                    $text = [Text.Encoding]::ASCII.GetString((New-Text $s[1]))
                    Set-Content -LiteralPath $p -Stream $s[0] -Value $text -NoNewline -Encoding ASCII
                    $bytes = [Text.Encoding]::ASCII.GetBytes($text)
                    $streams.Add("S`t$($f.Path)`t$($s[0])`t$($bytes.Length)`t$(Hex $sha.ComputeHash($bytes))`t$([int]$gone)")
                }
                if ($gone) { $toDelete += $f }
            }
            # the data must be on the disk before the files go: a file deleted while its data is still in the cache never gets it written
            Write-VolumeCache -DriveLetter $letter
            foreach ($f in $toDelete) {
                Remove-Item -LiteralPath (Join-Path $root ($f.Path -replace '/', '\')) -Force
                $deleted.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)")
            }
            [IO.File]::WriteAllLines((Join-Path $Out "$Name.streams.tsv"), $streams)
        }
        "delete-folder" {
            $top = $tops[$rng.Next($tops.Count)]
            Remove-Item -LiteralPath (Join-Path $root $top) -Recurse -Force
            foreach ($f in $files) { if ($f.Path.StartsWith("$top/")) { $deleted.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)") } }
        }
        "delete-then-write" {
            foreach ($f in $files) {
                if ($rng.Next(100) -lt $DeletePercent) {
                    Remove-Item -LiteralPath (Join-Path $root ($f.Path -replace '/', '\')) -Force
                    $deleted.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)")
                }
            }
            Write-VolumeCache -DriveLetter $letter
            New-Item -ItemType Directory -Force (Join-Path $root "refill") | Out-Null
            $room = [int64]((Get-Volume -DriveLetter $letter).SizeRemaining - 2MB)
            $written = 0; $k = 0
            while ($written -lt $room) {
                $n = [int][Math]::Min(8MB, $room - $written)
                $piece = New-Object byte[] $n; $rng.NextBytes($piece)
                [IO.File]::WriteAllBytes((Join-Path $root ("refill\r{0:D3}.bin" -f $k)), $piece); $written += $n; $k++
            }
        }
        "delete-one-fragmented" {
            $f = $files | Where-Object { $_.Path -eq "archive_a.bin" }
            Remove-Item -LiteralPath (Join-Path $root "archive_a.bin") -Force
            $deleted.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)")
        }
        "delete-fragmented" {
            foreach ($f in $files) {
                if ($f.Path -like "archive_*.bin") {
                    Remove-Item -LiteralPath (Join-Path $root ($f.Path -replace '/', '\')) -Force
                    $deleted.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)")
                }
            }
        }
        "quick-format-sim" {
            Write-VolumeCache -DriveLetter $letter
            Run-Diskpart "select vdisk file=`"$vhd`"`ndetach vdisk`n" | Out-Null
            $fresh = Join-Path $Out "$Name.fresh.vhd"
            Run-Diskpart @"
create vdisk file="$fresh" maximum=$SizeMB type=fixed
select vdisk file="$fresh"
attach vdisk
convert gpt
create partition primary
format fs=$fsName quick label=$label
detach vdisk
"@ | Out-Null
            Add-Type -TypeDefinition @"
using System.IO;
public static class Overlay {
    // copies every 4 KB block of `fresh` that is not all zeros over the same place in `old`
    public static void Run(string old, string fresh) {
        using (var a = new FileStream(old, FileMode.Open, FileAccess.ReadWrite))
        using (var b = new FileStream(fresh, FileMode.Open, FileAccess.Read)) {
            var buf = new byte[4096];
            for (long off = 0; off + 4096 <= b.Length; off += 4096) {
                b.Position = off;
                b.Read(buf, 0, 4096);
                bool any = false;
                for (int i = 0; i < 4096; i++) if (buf[i] != 0) { any = true; break; }
                if (any) { a.Position = off; a.Write(buf, 0, 4096); }
            }
        }
    }
}
"@
            [Overlay]::Run($vhd, $fresh)
            Remove-Item $fresh
            foreach ($f in $files) { $deleted.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)") }
        }
        "quick-format" {
            Format-Volume -DriveLetter $letter -FileSystem $fsName -NewFileSystemLabel $label -Full:$false -Force | Out-Null
            foreach ($f in $files) { $deleted.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)") }
        }
    }
    if (Test-Path "${letter}:\\") { Write-VolumeCache -DriveLetter $letter }
    [IO.File]::WriteAllLines((Join-Path $Out "$Name.manifest.tsv"), $manifest)
    [IO.File]::WriteAllLines((Join-Path $Out "$Name.deleted.tsv"), $deleted)
    Write-Host "made $vhd ($Fs, $SizeMB MB): $($files.Count) files, $([math]::Round($total / 1MB)) MB, $($deleted.Count) removed by '$Scenario'"
} finally {
    Run-Diskpart "select vdisk file=`"$vhd`"`ndetach vdisk`n" | Out-Null
}
