# Makes a virtual disk for LOOKING at recovery: files that look like something (landscape pictures with a caption, letters, reports, a PDF),
# some deleted, and the aftermath of each kind: deleted and untouched, partly overwritten by newer files, overwritten, and names that only a
# folder's index still remembers. Needs an administrator PowerShell. Not for measuring (make-lab.ps1 does that); the pictures are meant to be
# recognised in the preview.
#   .\tools\lab\make-demo.ps1 -Out D:\lab\demo -Name demo-computer -Kind computer
#   .\tools\lab\make-demo.ps1 -Out D:\lab\demo -Name demo-camera   -Kind camera -Fs exfat -SizeMB 64
# Writes <Name>.vhd (a fixed VHD: choose it with "+ Image or RAID set" in Recover), <Name>.manifest.tsv and <Name>.deleted.tsv (as make-lab.ps1).
param(
    [Parameter(Mandatory)][string]$Out,
    [Parameter(Mandatory)][string]$Name,
    [ValidateSet("computer", "camera")][string]$Kind = "computer",
    [ValidateSet("ntfs", "exfat")][string]$Fs = "ntfs",
    [int]$SizeMB = 192,
    [int]$Seed = 3,
    # how much of what was deleted is written over afterwards (computer only)
    [int]$OverwritePercent = 45
)
$ErrorActionPreference = "Stop"
if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole("Administrators")) { throw "run this in an elevated PowerShell" }
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.IO.Compression
# film grain, so that a picture is the size of a real photograph (smooth gradients make a 100 KB file, which is too small to overwrite in part)
Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @"
using System; using System.Drawing; using System.Drawing.Imaging; using System.Runtime.InteropServices;
public static class Grain {
    public static void Apply(Bitmap b, int amp, int seed) {
        var r = new Random(seed);
        var d = b.LockBits(new Rectangle(0, 0, b.Width, b.Height), ImageLockMode.ReadWrite, PixelFormat.Format32bppArgb);
        int n = Math.Abs(d.Stride) * b.Height; var buf = new byte[n];
        Marshal.Copy(d.Scan0, buf, 0, n);
        for (int i = 0; i < n; i += 4) { int v = r.Next(-amp, amp + 1); for (int c = 0; c < 3; c++) { int x = buf[i + c] + v; buf[i + c] = (byte)(x < 0 ? 0 : x > 255 ? 255 : x); } }
        Marshal.Copy(buf, 0, d.Scan0, n);
        b.UnlockBits(d);
    }
}
"@

function Run-Diskpart([string]$text) {
    $f = [IO.Path]::GetTempFileName()
    Set-Content -Path $f -Value $text -Encoding ascii
    $o = & diskpart.exe /s $f 2>&1 | Out-String
    Remove-Item $f
    return $o
}
# Windows tells a virtual disk about every cluster a delete frees (TRIM) and the disk then zeroes it: deleted files would come back as zeros. For this
# run NTFS is told not to (a system setting, put back as it was when the script ends, whatever happens).
$trimWas = $null
if ((((& fsutil behavior query DisableDeleteNotify) -join ' ')) -match 'NTFS DisableDeleteNotify = (\d)') { $trimWas = $Matches[1] }
if ($trimWas -eq '0') { & fsutil behavior set DisableDeleteNotify NTFS 1 | Out-Null }

New-Item -ItemType Directory -Force $Out | Out-Null
$vhd = Join-Path $Out "$Name.vhd"
if (Test-Path $vhd) { throw "$vhd already exists; not overwriting it" }
$letter = ("Z", "Y", "X", "W", "V", "U", "T") | Where-Object { -not (Test-Path "${_}:\") } | Select-Object -First 1
if (-not $letter) { throw "no free drive letter" }
$label = if ($Kind -eq "camera") { "EOS_DIGITAL" } else { "DEMO" }
$o = Run-Diskpart @"
create vdisk file="$vhd" maximum=$SizeMB type=fixed
select vdisk file="$vhd"
attach vdisk
convert gpt
create partition primary
format fs=$Fs quick label=$label
assign letter=$letter
"@
Start-Sleep 2
$root = "${letter}:\"
if (-not (Test-Path $root)) { Write-Host $o; throw "the new disk did not mount as ${letter}:" }

$rng = [Random]::new($Seed)
$sha = [Security.Cryptography.SHA256]::Create()
$files = [Collections.Generic.List[object]]::new()
$manifest = [Collections.Generic.List[string]]::new()
$deleted = [Collections.Generic.List[string]]::new()
function Hex([byte[]]$b) { ([BitConverter]::ToString($b) -replace '-', '').ToLower() }
function Add-File([string]$rel, [byte[]]$data, [datetime]$when) {
    $p = Join-Path $root ($rel -replace '/', '\')
    New-Item -ItemType Directory -Force (Split-Path $p) | Out-Null
    [IO.File]::WriteAllBytes($p, $data)
    [IO.File]::SetLastWriteTime($p, $when)
    $files.Add([pscustomobject]@{ Path = $rel; Size = $data.Length; Hash = (Hex $sha.ComputeHash($data)) })
}
function When() { (Get-Date "2023-01-10").AddDays($rng.Next(0, 700)).AddMinutes($rng.Next(0, 1400)) }

# ---- content that looks like something ----
function Hsv([double]$h, [double]$s, [double]$v) {
    $c = $v * $s; $x = $c * (1 - [Math]::Abs((($h / 60) % 2) - 1)); $m = $v - $c
    switch ([int][Math]::Floor($h / 60) % 6) { 0 { $r = $c; $g = $x; $b = 0 } 1 { $r = $x; $g = $c; $b = 0 } 2 { $r = 0; $g = $c; $b = $x } 3 { $r = 0; $g = $x; $b = $c } 4 { $r = $x; $g = 0; $b = $c } default { $r = $c; $g = 0; $b = $x } }
    [Drawing.Color]::FromArgb([int](255 * ($r + $m)), [int](255 * ($g + $m)), [int](255 * ($b + $m)))
}
function New-Scene([string]$title, [int]$w, [int]$h, [double]$hue, [string]$fmt) {
    $bmp = [Drawing.Bitmap]::new($w, $h)
    $g = [Drawing.Graphics]::FromImage($bmp); $g.SmoothingMode = 'AntiAlias'; $g.TextRenderingHint = 'AntiAlias'
    $rect = [Drawing.Rectangle]::new(0, 0, $w, $h)
    $g.FillRectangle([Drawing.Drawing2D.LinearGradientBrush]::new($rect, (Hsv $hue 0.6 0.95), (Hsv (($hue + 35) % 360) 0.25 1.0), 90), $rect)
    $sx = $rng.Next([int]($w * 0.2), [int]($w * 0.8)); $sy = [int]($h * (0.22 + 0.15 * $rng.NextDouble())); $r = [int]($h * 0.09)
    $g.FillEllipse([Drawing.SolidBrush]::new([Drawing.Color]::FromArgb(235, 255, 244, 200)), $sx - $r, $sy - $r, 2 * $r, 2 * $r)
    for ($k = 0; $k -lt 3; $k++) {
        $pts = [Collections.Generic.List[Drawing.PointF]]::new()
        $base = $h * (0.55 + 0.12 * $k); $ph = $rng.NextDouble() * 6
        $pts.Add([Drawing.PointF]::new(0, $h))
        for ($x = 0; $x -le $w; $x += [int]($w / 20)) { $pts.Add([Drawing.PointF]::new($x, $base - $h * 0.08 * [Math]::Sin($x / $w * 6.28 * (1 + $k * 0.5) + $ph))) }
        $pts.Add([Drawing.PointF]::new($w, $h))
        $g.FillPolygon([Drawing.SolidBrush]::new((Hsv (($hue + 200 + $k * 15) % 360) (0.35 + 0.1 * $k) (0.75 - 0.2 * $k))), $pts.ToArray())
    }
    $font = [Drawing.Font]::new('Segoe UI', [float]($h * 0.05), [Drawing.FontStyle]::Bold, [Drawing.GraphicsUnit]::Pixel)
    $g.DrawString($title, $font, [Drawing.Brushes]::White, [float]($w * 0.03), [float]($h * 0.89))
    $g.Dispose()
    [Grain]::Apply($bmp, 14, $rng.Next())
    $ms = [IO.MemoryStream]::new()
    if ($fmt -eq 'jpg') {
        $enc = [Drawing.Imaging.ImageCodecInfo]::GetImageEncoders() | Where-Object { $_.MimeType -eq 'image/jpeg' }
        $ep = [Drawing.Imaging.EncoderParameters]::new(1)
        $ep.Param[0] = [Drawing.Imaging.EncoderParameter]::new([Drawing.Imaging.Encoder]::Quality, [long]88)
        $bmp.Save($ms, $enc, $ep)
    } else { $bmp.Save($ms, [Drawing.Imaging.ImageFormat]::Png) }
    $bmp.Dispose()
    return $ms.ToArray()
}
$sentences = "The meeting moved to Thursday because the room was taken.", "Please find the figures for the third quarter attached.", "We agreed to keep the budget as it is until March.", "Thank you for the quick reply; I will send the signed copy tomorrow.", "The new schedule starts next week and runs until the end of June.", "I have not heard back from the landlord about the heating.", "Remember to book the tickets before the prices go up again.", "The report is almost done; only the summary is missing.", "Could you check the numbers in the second table once more?", "Dinner on Saturday at eight, at the place near the station."
function New-Letter([string]$to, [int]$paras) {
    $sb = [Text.StringBuilder]::new()
    [void]$sb.AppendLine("Dear $to,`r`n")
    for ($i = 0; $i -lt $paras; $i++) { for ($j = 0; $j -lt 4; $j++) { [void]$sb.Append($sentences[$rng.Next($sentences.Count)] + " ") }; [void]$sb.AppendLine("`r`n") }
    [void]$sb.AppendLine("Best regards,`r`nAlex")
    return [Text.Encoding]::UTF8.GetBytes($sb.ToString())
}
function New-Pdf([string]$title, [int]$paras) {
    $text = [Text.Encoding]::ASCII.GetString((New-Letter "all" $paras)) -replace '[()\\]', ''
    $stream = "BT /F1 12 Tf 50 780 Td 16 TL ($title) Tj T* T* " + (($text -split "`r?`n" | Where-Object { $_ } | ForEach-Object { "($_) Tj T*" }) -join ' ') + " ET"
    $body = "%PDF-1.4`n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj`n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj`n3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >> endobj`n4 0 obj << /Length $($stream.Length) >> stream`n$stream`nendstream endobj`n5 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj`ntrailer << /Root 1 0 R >>`n%%EOF`n"
    return [Text.Encoding]::ASCII.GetBytes($body)
}
function New-Docx([string]$title, [int]$paras) {
    $ms = [IO.MemoryStream]::new()
    $zip = [IO.Compression.ZipArchive]::new($ms, [IO.Compression.ZipArchiveMode]::Create, $true)
    $text = [Security.SecurityElement]::Escape([Text.Encoding]::UTF8.GetString((New-Letter "team" $paras)))
    foreach ($e in @(@("[Content_Types].xml", '<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>'), @("_rels/.rels", '<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>'), @("word/document.xml", "<?xml version=`"1.0`"?><w:document xmlns:w=`"http://schemas.openxmlformats.org/wordprocessingml/2006/main`"><w:body><w:p><w:r><w:t>$title</w:t></w:r></w:p><w:p><w:r><w:t>$text</w:t></w:r></w:p></w:body></w:document>"))) {
        $en = $zip.CreateEntry($e[0]); $sw = [IO.StreamWriter]::new($en.Open()); $sw.Write($e[1]); $sw.Close()
    }
    $zip.Dispose(); return $ms.ToArray()
}
function New-Noise([int]$n) { $b = New-Object byte[] $n; $rng.NextBytes($b); return $b }
function New-ZipOfNoise([int]$each, [string[]]$names) {
    $ms = [IO.MemoryStream]::new(); $zip = [IO.Compression.ZipArchive]::new($ms, [IO.Compression.ZipArchiveMode]::Create, $true)
    foreach ($n in $names) { $en = $zip.CreateEntry($n, [IO.Compression.CompressionLevel]::Optimal); $st = $en.Open(); $bytes = New-Noise $each; $st.Write($bytes, 0, $bytes.Length); $st.Close() }
    $zip.Dispose(); return $ms.ToArray()
}

try {
    if ($Kind -eq "computer") {
        $places = "Lisbon", "Sintra", "Porto", "Cascais", "Évora", "Faro"
        for ($i = 0; $i -lt 14; $i++) { $n = 2041 + $i; Add-File ("Photos/Holiday 2024/IMG_$n.jpg") (New-Scene "$($places[$i % 6]) · IMG_$n" 3000 2000 ($rng.Next(0, 360)) 'jpg') (When) }
        for ($i = 0; $i -lt 8; $i++) { $n = 118 + $i; Add-File ("Photos/Family/Birthday $(2022 + $i % 2)/DSC_0$n.jpg") (New-Scene "Birthday · DSC_0$n" 2400 1600 ($rng.Next(0, 360)) 'jpg') (When) }
        for ($i = 0; $i -lt 3; $i++) { Add-File ("Photos/Screenshots/Screenshot $($i + 1).png") (New-Scene "Screenshot $($i + 1)" 1600 900 ($rng.Next(0, 360)) 'png') (When) }
        Add-File "Documents/Tax/2023-return.pdf" (New-Pdf "Tax return 2023" 40) (When)
        Add-File "Documents/Tax/2022-return.pdf" (New-Pdf "Tax return 2022" 30) (When)
        Add-File "Documents/Tax/receipts.zip" (New-ZipOfNoise 400000 @("receipt-01.jpg", "receipt-02.jpg", "receipt-03.jpg")) (When)
        foreach ($to in "Anna", "the landlord", "Mr Costa", "the bank", "Peter") { Add-File ("Documents/Letters/Letter to $to.txt") (New-Letter $to 6) (When) }
        Add-File "Work/Reports/Q3-report.docx" (New-Docx "Q3 report" 120) (When)
        Add-File "Work/Reports/Q4-forecast.docx" (New-Docx "Q4 forecast" 90) (When)
        Add-File "Work/Slides/pitch-deck.pdf" (New-Pdf "Pitch deck" 220) (When)
        Add-File "Desktop/notes.txt" (New-Letter "me" 3) (When)
        Add-File "Desktop/todo.txt" (New-Letter "me" 2) (When)
        Write-VolumeCache -DriveLetter $letter
        foreach ($f in $files) { $manifest.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)") }
        $folders = [Collections.Generic.SortedSet[string]]::new()
        foreach ($f in $files) { $parts = $f.Path -split '/'; for ($k = 1; $k -lt $parts.Count; $k++) { [void]$folders.Add(($parts[0..($k - 1)] -join '/')) } }
        foreach ($d in $folders) { $manifest.Add("D`t$d`t0`t") }
        # 1. names that only the index of a folder remembers: 100 files in a folder, 70 deleted, then 50 new files take over the freed records.
        #    This is done first, so that those new files do not use up the records of the pictures deleted below.
        New-Item -ItemType Directory -Force (Join-Path $root "Old projects") | Out-Null
        $made = @()
        for ($i = 0; $i -lt 100; $i++) {
            $rel = "Old projects/project-notes-with-a-fairly-long-name-{0:D3}.txt" -f $i
            $data = New-Letter "team" 2
            [IO.File]::WriteAllBytes((Join-Path $root ($rel -replace '/', '\')), $data)
            $made += [pscustomobject]@{ Path = $rel; Size = $data.Length; Hash = (Hex $sha.ComputeHash($data)) }
        }
        Write-VolumeCache -DriveLetter $letter
        foreach ($m in $made) {
            $manifest.Add("F`t$($m.Path)`t$($m.Size)`t$($m.Hash)")
            if ($rng.Next(100) -lt 70) { Remove-Item -LiteralPath (Join-Path $root ($m.Path -replace '/', '\')) -Force; $deleted.Add("F`t$($m.Path)`t$($m.Size)`t$($m.Hash)") }
        }
        New-Item -ItemType Directory -Force (Join-Path $root "Archive 2024") | Out-Null
        for ($i = 0; $i -lt 50; $i++) { [IO.File]::WriteAllBytes((Join-Path $root ("Archive 2024\scan-{0:D3}.txt" -f $i)), (New-Letter "archive" 2)) }
        Write-VolumeCache -DriveLetter $letter
        # 2. delete about half of the pictures and documents (not the desktop ones)
        $deletedBytes = 0
        foreach ($f in $files) {
            if ($f.Path -notlike "Desktop/*" -and $rng.Next(100) -lt 55) {
                Remove-Item -LiteralPath (Join-Path $root ($f.Path -replace '/', '\')) -Force
                $deleted.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)"); $deletedBytes += $f.Size
            }
        }
        Write-VolumeCache -DriveLetter $letter
        # 3. ONE large newer file fills the disk until only part of the deleted files' room is left. One file uses one file record: many small
        #    ones would use up the records of the deleted files too, and those files would vanish instead of showing as overwritten. Windows
        #    puts the file in the untouched end of the disk first and then in the holes the deleted files left, in pieces; so the last of those
        #    holes are overwritten (whole, and one in part) and the rest are untouched.
        $keep = [int64]($deletedBytes * (100 - $OverwritePercent) / 100)
        New-Item -ItemType Directory -Force (Join-Path $root "Downloads") | Out-Null
        $room = (Get-Volume -DriveLetter $letter).SizeRemaining - $keep
        $filler = [IO.File]::Create((Join-Path $root "Downloads\windows-update-cache.bin"))
        $chunk = New-Object byte[] (1MB)
        for ($written = 0L; $written -lt $room; $written += $chunk.Length) {
            $rng.NextBytes($chunk)
            $filler.Write($chunk, 0, [int][Math]::Min($chunk.Length, $room - $written))
        }
        $filler.Close()
        Write-VolumeCache -DriveLetter $letter
    } else {
        # a camera card: DCIM/100CANON, deleted pictures and nothing written afterwards, which is the case that recovers best
        for ($i = 0; $i -lt 36; $i++) { $n = 4101 + $i; Add-File ("DCIM/100CANON/IMG_$n.JPG") (New-Scene "IMG_$n" 3000 2000 ($rng.Next(0, 360)) 'jpg') (When) }
        Write-VolumeCache -DriveLetter $letter
        foreach ($f in $files) { $manifest.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)") }
        $manifest.Add("D`tDCIM`t0`t"); $manifest.Add("D`tDCIM/100CANON`t0`t")
        foreach ($f in $files) {
            if ($rng.Next(100) -lt 40) { Remove-Item -LiteralPath (Join-Path $root ($f.Path -replace '/', '\')) -Force; $deleted.Add("F`t$($f.Path)`t$($f.Size)`t$($f.Hash)") }
        }
    }
    if (Test-Path "${letter}:\\") { Write-VolumeCache -DriveLetter $letter }
    [IO.File]::WriteAllLines((Join-Path $Out "$Name.manifest.tsv"), $manifest)
    [IO.File]::WriteAllLines((Join-Path $Out "$Name.deleted.tsv"), $deleted)
    Write-Host "made $vhd ($Fs, $SizeMB MB, $Kind): $($files.Count) files, $($deleted.Count) deleted"
} finally {
    if ($trimWas -eq '0') { & fsutil behavior set DisableDeleteNotify NTFS 0 | Out-Null }
    Run-Diskpart "select vdisk file=`"$vhd`"`ndetach vdisk`n" | Out-Null
}
