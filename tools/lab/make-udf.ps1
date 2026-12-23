# Makes UDF disc images with Windows' own image builder (IMAPI2), for testing the UDF reader on volumes this project did not write. No
# administrator rights needed. Writes into -Out: udf-102.iso, udf-150.iso, udf-201.iso (UDF 1.02, 1.50, 2.01) and udf.manifest.txt
# ("path size sha256" per file, backslashes in paths), the files being in a folder tree of random bytes.
#   .\tools\lab\make-udf.ps1 -Out D:\lab
param([Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force $Out | Out-Null
$src = Join-Path ([IO.Path]::GetTempPath()) "totality-udf-src"
Remove-Item $src -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force "$src\docs\deep", "$src\pics" | Out-Null
$rng = [Random]::new(7)
function Put($rel, $n) { $b = New-Object byte[] $n; $rng.NextBytes($b); [IO.File]::WriteAllBytes("$src\$rel", $b) }
Put "small.bin" 300                  # small enough to be stored inside its file entry
Put "docs\report.dat" 100000
Put "docs\deep\big.bin" 3000000
Put "pics\photo one.jpg" 20000
Put "pics\Zażółć.txt" 5000
[IO.File]::WriteAllText("$src\readme.txt", ("hello udf " * 200))
# a COM stream cannot be cast in PowerShell, but can in C#
Add-Type -TypeDefinition @"
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
public static class IsoWriter {
    public static long Write(object comStream, string path) {
        IStream s = (IStream)comStream;
        STATSTG stat; s.Stat(out stat, 1);
        long left = stat.cbSize, total = 0;
        byte[] buf = new byte[1 << 20];
        IntPtr pcb = Marshal.AllocHGlobal(4);
        using (FileStream f = File.Create(path)) {
            while (left > 0) {
                int n = (int)Math.Min(left, buf.Length);
                s.Read(buf, n, pcb);
                int got = Marshal.ReadInt32(pcb);
                if (got <= 0) break;
                f.Write(buf, 0, got); left -= got; total += got;
            }
        }
        Marshal.FreeHGlobal(pcb);
        return total;
    }
}
"@
foreach ($rev in 0x102, 0x150, 0x201) {
    $fsi = New-Object -ComObject IMAPI2FS.MsftFileSystemImage
    $fsi.FileSystemsToCreate = 4          # UDF only
    $fsi.UDFRevision = $rev
    $fsi.VolumeName = "LABUDF"
    $fsi.Root.AddTree($src, $false)
    $res = $fsi.CreateResultImage()
    $file = Join-Path $Out ("udf-{0:x}.iso" -f $rev)
    Remove-Item $file -ErrorAction SilentlyContinue
    "{0}: {1} bytes" -f $file, [IsoWriter]::Write($res.ImageStream, $file)
}
Get-ChildItem $src -Recurse -File | ForEach-Object { "{0} {1} {2}" -f $_.FullName.Substring($src.Length + 1), $_.Length, (Get-FileHash $_.FullName).Hash.ToLower() } | Set-Content (Join-Path $Out "udf.manifest.txt") -Encoding utf8
