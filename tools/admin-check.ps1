# Checks that need an elevated shell. Run it from an ADMINISTRATOR PowerShell in the repo root:
#
#     .\tools\admin-check.ps1                    # everything below except the Mac disk step
#     .\tools\admin-check.ps1 -InspectMacDisk    # also `totality-cli inspect --disk N` (READ-ONLY) on a disk with an APFS partition
#     .\tools\admin-check.ps1 -SkipProbe         # skip steps 1-2 (disk list and the ~20 s journal listing), run only step 3
#
# What it does (nothing here ever writes to a physical disk or to your real Totality settings):
#   1  lists the physical disks with partitions (`totality-cli disks`, partition info needs admin)
#   2  asks Windows about each fixed NTFS drive's USN journal and MFT (`fsutil`, read-only) and reads the whole journal
#      listing of the drive once, read-only, to time it
#   2b NTFS fast scan (E2): `totality-cli ntfs-compare <drive>` for every fixed NTFS drive (scans it from the $MFT AND by walking,
#      prints times, memory and every difference; read-only), plus a leak check (20 cancelled scans, handle count stays flat)
#   3  starts Totality ELEVATED with a scratch settings folder, waits for its search index of every fixed drive, and checks
#        - Totality reports administrator, the pipe answers an elevated client AND a normal (non-elevated) client
#        - how many items C: has as administrator, and how long the scan took
#        - a second NON-elevated launch (`Totality.exe --search ...`): does it reach the elevated instance or start another one?
#        - the global hotkey reaches the elevated Totality (key presses injected from this shell and from a normal-rights task)
#   4  with -InspectMacDisk: read-only `inspect` of an APFS disk
# It closes a running Totality first and starts a normal (non-elevated) Totality again at the end (-NoRestart to skip that).
# The report is written to dist\admin-check-report.txt (and printed). Send me that file or tell me to read it.
param([switch]$InspectMacDisk, [switch]$KeepBlockRunning, [switch]$NoRestart, [switch]$SkipProbe, [switch]$SkipNtfsCompare)
$ErrorActionPreference = 'Continue'
$origAppData = $env:APPDATA
$root = Split-Path -Parent $PSScriptRoot
$report = Join-Path $root 'dist\admin-check-report.txt'
New-Item -ItemType Directory -Force (Split-Path $report) | Out-Null
Set-Content -Path $report -Value "Totality admin check, $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')" -Encoding UTF8
function Log($m) { Write-Host $m; Add-Content -Path $report -Value $m -Encoding UTF8 }
function Pass($n, $c, $extra = '') { Log ("{0} {1}{2}" -f $(if ($c) { 'PASS' } else { 'FAIL' }), $n, $(if ($extra) { '  ' + $extra } else { '' })) }

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) { Write-Host 'This script needs an ADMINISTRATOR PowerShell (right-click PowerShell > Run as administrator), then cd to the repo.' -ForegroundColor Red; exit 1 }
$cli = Join-Path $root 'target\release\totality-cli.exe'
$exe = Join-Path $root 'target\release\Totality.exe'
foreach ($f in $cli, $exe) { if (-not (Test-Path $f)) { Write-Host "missing $f - build first (.\build-app.ps1 -Release; cargo build --release -p totality-cli)" -ForegroundColor Red; exit 1 } }
Log "Windows: $((Get-CimInstance Win32_OperatingSystem).Caption) $((Get-CimInstance Win32_OperatingSystem).Version), user $env:USERNAME, elevated: $isAdmin"
Log "Totality.exe: $((Get-Item $exe).LastWriteTime)  totality-cli.exe: $((Get-Item $cli).LastWriteTime)"

# ------------------------------------------------------------------ 1 disks
if (-not $SkipProbe) {
Log "`n=== 1. physical disks (totality-cli disks) ==="
$disks = & $cli disks 2>&1
$disks | ForEach-Object { Log "  $_" }
Pass 'totality-cli disks ran' ($LASTEXITCODE -eq 0)
Pass 'partition info is available (no "needs an elevated shell" hint)' (-not ($disks -match 'needs an elevated shell'))
$apfsDisks = @()
$cur = $null

foreach ($l in $disks) { if ($l -match '^disk (\d+):') { $cur = [int]$Matches[1] }; if ($l -match '<- APFS' -and $cur -ne $null) { $apfsDisks += $cur } }
Log "  disks with an APFS partition: $(if ($apfsDisks) { $apfsDisks -join ', ' } else { 'none' })"

# ------------------------------------------------------------------ 2 USN / MFT probe
Log "`n=== 2. NTFS journal and MFT (read-only probe for the future NTFS fast scan) ==="
Add-Type -TypeDefinition @'
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class UsnProbe {
  [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
  static extern SafeFileHandle CreateFile(string name, uint access, uint share, IntPtr sa, uint disp, uint flags, IntPtr t);
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern bool DeviceIoControl(SafeFileHandle h, uint code, byte[] inBuf, int inLen, byte[] outBuf, int outLen, out int ret, IntPtr ov);
  // Opens the volume read-only, asks for the USN journal and lists every record once (FSCTL_ENUM_USN_DATA). No writes.
  public static string Run(string drive) {
    var h = CreateFile(@"\\.\" + drive, 0x80000000 /*GENERIC_READ*/, 7 /*share all*/, IntPtr.Zero, 3 /*OPEN_EXISTING*/, 0, IntPtr.Zero);
    if (h.IsInvalid) return "cannot open the volume: error " + Marshal.GetLastWin32Error();
    using (h) {
      var jd = new byte[80]; int ret;
      if (!DeviceIoControl(h, 0x900f4 /*FSCTL_QUERY_USN_JOURNAL*/, null, 0, jd, jd.Length, out ret, IntPtr.Zero))
        return "no USN journal (error " + Marshal.GetLastWin32Error() + ")";
      ulong id = BitConverter.ToUInt64(jd, 0); long first = BitConverter.ToInt64(jd, 8), next = BitConverter.ToInt64(jd, 16), max = BitConverter.ToInt64(jd, 40);
      var inb = new byte[24]; BitConverter.GetBytes(0UL).CopyTo(inb, 0); BitConverter.GetBytes(0L).CopyTo(inb, 8); BitConverter.GetBytes(next).CopyTo(inb, 16);
      var buf = new byte[1 << 20]; long n = 0, dirs = 0; var sw = Stopwatch.StartNew();
      while (true) {
        if (!DeviceIoControl(h, 0x900b3 /*FSCTL_ENUM_USN_DATA*/, inb, inb.Length, buf, buf.Length, out ret, IntPtr.Zero)) {
          int e = Marshal.GetLastWin32Error();
          if (e == 38) break; // ERROR_HANDLE_EOF: done
          return "journal ok (id " + id.ToString("x") + ") but listing failed: error " + e + " after " + n + " records";
        }
        Array.Copy(buf, 0, inb, 0, 8);
        int off = 8;
        while (off < ret) {
          int len = BitConverter.ToInt32(buf, off); if (len <= 0) break;
          uint attr = BitConverter.ToUInt32(buf, off + 52); // USN_RECORD_V2.FileAttributes
          if ((attr & 0x10) != 0) dirs++;
          n++; off += len;
        }
      }
      sw.Stop();
      return string.Format("journal id {0:x}, first usn {1}, next usn {2}, max size {3} MB | listed {4:N0} records ({5:N0} folders) in {6} ms = {7:N0} records/s",
        id, first, next, max / 1048576, n, dirs, sw.ElapsedMilliseconds, n * 1000.0 / Math.Max(1, sw.ElapsedMilliseconds));
    }
  }
}
'@
foreach ($v in @(Get-Volume | Where-Object { $_.DriveType -eq 'Fixed' -and $_.DriveLetter -and $_.FileSystem -eq 'NTFS' })) {
  $d = "$($v.DriveLetter):"
  Log "  $d  ($($v.FileSystemLabel), $([math]::Round($v.Size/1GB)) GB NTFS)"
  fsutil fsinfo ntfsinfo $d 2>&1 | Where-Object { $_ -match 'Mft Valid Data Length|Bytes Per FileRecord|Mft Zone|Number Sectors|Bytes Per Cluster' } | ForEach-Object { Log "      $($_.Trim())" }
  fsutil usn queryjournal $d 2>&1 | Where-Object { $_ -match 'Usn Journal ID|First Usn|Next Usn|Maximum Size|Error' } | ForEach-Object { Log "      $($_.Trim())" }
  $r = [UsnProbe]::Run($d)
  Log "      probe: $r"
  Pass "USN journal of $d can be listed" ($r -match 'listed \d')
}

}   # end of steps 1 and 2

# ------------------------------------------------------------------ 2b NTFS fast scan vs walk
if (-not $SkipNtfsCompare) {
  Log "`n=== 2b. NTFS fast scan (reads the `$MFT, read-only) compared with a walk ==="
  $ntfsDrives = @(Get-CimInstance Win32_LogicalDisk -Filter "DriveType=3" | Where-Object { $_.FileSystem -eq 'NTFS' } | ForEach-Object { $_.DeviceID })
  Log "  fixed NTFS drives: $($ntfsDrives -join ', ')"
  foreach ($d in $ntfsDrives) {
    Log "  --- totality-cli ntfs-compare $d"
    $o = & $cli ntfs-compare $d 2>&1
    $code = $LASTEXITCODE
    $o | ForEach-Object { Log "    $_" }
    Pass "ntfs-compare $d (item sets differ by < 0.5 %, sizes/times/attributes agree)" ($code -eq 0) "exit code $code"
  }
  if ($ntfsDrives -contains 'C:') {
    Log "  --- totality-cli ntfs-compare C: --leak-check"
    $o = & $cli ntfs-compare C: --leak-check 2>&1
    $code = $LASTEXITCODE
    $o | ForEach-Object { Log "    $_" }
    Pass 'no handle leak over 20 cancelled NTFS scans, cancel answered within 1 s' ($code -eq 0)
  }
}
if ($null -eq $apfsDisks) { $apfsDisks = @() }

# ------------------------------------------------------------------ 3 Totality elevated
Log "`n=== 3. Totality running elevated ==="
$scratch = Join-Path $env:TEMP "totality-admin-check-$PID"
New-Item -ItemType Directory -Force "$scratch\wv" | Out-Null
Stop-Process -Name Totality -Force -ErrorAction SilentlyContinue; Start-Sleep 1
$env:APPDATA = $scratch                       # a scratch settings + index folder: your real Totality data is untouched
$env:WEBVIEW2_USER_DATA_FOLDER = "$scratch\wv"
$block = Start-Process $exe -PassThru
$sw = [Diagnostics.Stopwatch]::StartNew()
$up = $false
for ($i = 0; $i -lt 60; $i++) { $o = & $cli search --pipe --limit 1 x 2>&1; if ($LASTEXITCODE -ne 2) { $up = $true; break }; Start-Sleep 1 }
Pass 'elevated Totality answers on the pipe to an elevated client' $up "after $([math]::Round($sw.Elapsed.TotalSeconds,1)) s"
# the status operation is not in totality-cli, so talk to the pipe directly with a small .NET client
function PipeStatus {
  for ($try = 0; $try -lt 4; $try++) {
    try {
      $c = New-Object IO.Pipes.NamedPipeClientStream('.', 'totality-search-v1', [IO.Pipes.PipeDirection]::InOut, [IO.Pipes.PipeOptions]::None, [Security.Principal.TokenImpersonationLevel]::Identification)
      $c.Connect(3000)
      $w = New-Object IO.StreamWriter($c); $w.AutoFlush = $true; $w.Write("{`"v`":1,`"op`":`"status`"}`n")
      $r = New-Object IO.StreamReader($c); $line = $r.ReadLine(); $c.Dispose()
      if ($line) { return ($line | ConvertFrom-Json) }
    } catch { }
    Start-Sleep -Milliseconds 200
  }
  return $null
}
$st = PipeStatus
Pass 'Totality reports it is running as administrator' ($st -and $st.admin -eq $true) $(if ($st) { "version $($st.version)" } else { 'no answer' })

# non-elevated clients: a scheduled task with a limited token runs as you without administrator rights
function RunNormal($name, $command, $waitSec = 25) {
  $out = Join-Path $scratch "$name.out"; Remove-Item $out -ErrorAction SilentlyContinue
  $act = New-ScheduledTaskAction -Execute 'cmd.exe' -Argument "/c ($command) > `"$out`" 2>&1"
  $prin = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType Interactive -RunLevel Limited
  Register-ScheduledTask -TaskName "BlockAdminCheck-$name" -Action $act -Principal $prin -Force | Out-Null
  Start-ScheduledTask -TaskName "BlockAdminCheck-$name"
  for ($i = 0; $i -lt $waitSec * 4; $i++) { Start-Sleep -Milliseconds 250; if ((Get-ScheduledTask -TaskName "BlockAdminCheck-$name").State -ne 'Running' -and (Test-Path $out)) { break } }
  Unregister-ScheduledTask -TaskName "BlockAdminCheck-$name" -Confirm:$false -ErrorAction SilentlyContinue
  if (Test-Path $out) { (Get-Content $out -Raw) } else { '' }
}
$who = RunNormal 'whoami' 'whoami /groups | findstr /i "Mandatory" '
Log "  (normal-rights task integrity level: $((($who -split "`n") | Where-Object { $_ -match 'Mandatory' } | Select-Object -First 1).Trim()))"
$o = RunNormal 'search' "`"$cli`" search --pipe --limit 2 report"
Log "  non-elevated client got: $(($o -split "`n" | Select-Object -First 2) -join ' | ')"
Pass 'a NORMAL (non-elevated) client can use the elevated Totality pipe' ($o -match '\\' -and $o -notmatch 'not running|could not talk')

# wait for the C: index as administrator
Log "  waiting for the indexes (up to 4 min)..."
$deadline = (Get-Date).AddMinutes(4); $ready = $false; $items = 0
while ((Get-Date) -lt $deadline) {
  $s = PipeStatus
  $c = $s.indexes | Where-Object { $_.location -eq 'pc:C:' }
  if ($c -and $c.state -eq 'ready') { $ready = $true; $items = $c.count; break }
  Start-Sleep 2
}
Pass 'C: index ready as administrator' $ready "$items items after $([math]::Round($sw.Elapsed.TotalSeconds)) s since start (a normal-rights scan of the same drive found 2,372,755 items earlier today; more here means admin can read folders a normal user cannot)"
foreach ($i in (PipeStatus).indexes) { Log "    $($i.location): $($i.state), $($i.count) items, scan_method=$($i.scan_method), scan $($i.scan_ms) ms" }
$cs = (PipeStatus).indexes | Where-Object { $_.location -eq 'pc:C:' }
Pass 'C: was indexed with the NTFS fast scan (scan_method = ntfs-mft)' ($cs -and $cs.scan_method -eq 'ntfs-mft') "scan_method=$($cs.scan_method), scan took $($cs.scan_ms) ms (target: under 30 s)"
Pass 'C: scan time under 30 s' ($cs -and $cs.scan_ms -gt 0 -and $cs.scan_ms -lt 30000) "$($cs.scan_ms) ms"

Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices; using System.Text;
public static class KB {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern void keybd_event(byte v, byte s, uint f, UIntPtr e);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc p, IntPtr l);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  // is the top-level window of process `pid` with exactly this title visible?
  public static bool Visible(uint pid, string title) {
    bool vis = false;
    EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (p != pid) return true;
      var sb = new StringBuilder(256); GetWindowText(h, sb, 256); if (sb.ToString() == title && IsWindowVisible(h)) { vis = true; return false; } return true; }, IntPtr.Zero);
    return vis;
  }
}
'@
# (finding windows by title alone also matches hidden windows of other programs, so look inside Totality's own process)
function PressHotkey { foreach ($k in 0x11, 0x12, 0x20) { [KB]::keybd_event($k, 0, 0, [UIntPtr]::Zero) }; foreach ($k in 0x20, 0x12, 0x11) { [KB]::keybd_event($k, 0, 2, [UIntPtr]::Zero) } }
# Totality itself says which of its windows are visible (the status answer), which is exact, unlike looking at windows from outside
function QuickVisible { $st = PipeStatus; if ($st -and $st.windows) { return [bool]$st.windows.quick_visible } else { return $null } }
function MainVisible { $st = PipeStatus; if ($st -and $st.windows) { return [bool]$st.windows.main_visible } else { return $null } }

# second launch without administrator rights
if (QuickVisible) { $null = 1 }   # (the quick window starts hidden)
$before = @(Get-Process Totality -ErrorAction SilentlyContinue).Count
$quickBefore = QuickVisible
$o = RunNormal 'second' "`"$exe`" --search second launch" 12
Start-Sleep 3
$quickAfter = QuickVisible
$after = @(Get-Process Totality -ErrorAction SilentlyContinue)
Log "  Totality processes before: $before, after a normal-rights 'Totality.exe --search': $($after.Count)  (ids: $(($after | ForEach-Object { $_.Id }) -join ', '))"
Pass 'a second launch without admin starts no extra Totality process' ($after.Count -eq $before)
Pass 'and its --search request REACHED the elevated Totality (the quick window opened)' (-not $quickBefore -and $quickAfter) "quick window before=$quickBefore after=$quickAfter"
if (-not $quickAfter) { Log '  -> a normal-rights launch did not reach the elevated Totality (the hand-over goes through the pipe; tell me).' }
else { PressHotkey; Start-Sleep -Milliseconds 600 }
# keep only the first process alive for the rest
Get-Process Totality | Where-Object { $_.Id -ne $block.Id } | Stop-Process -Force -ErrorAction SilentlyContinue

# hotkey
$vis0 = QuickVisible
PressHotkey; Start-Sleep -Milliseconds 700
$vis1 = QuickVisible
PressHotkey; Start-Sleep -Milliseconds 700
$vis2 = QuickVisible
Pass 'Ctrl+Alt+Space (injected from this elevated shell) shows and hides the quick window' (-not $vis0 -and $vis1 -and -not $vis2) "before=$vis0 after1=$vis1 after2=$vis2"
# the same key presses from a normal-rights process
$ks = Join-Path $scratch 'press.ps1'
@'
Add-Type -MemberDefinition '[DllImport("user32.dll")] public static extern void keybd_event(byte v, byte s, uint f, UIntPtr e);' -Name K -Namespace W
foreach ($k in 0x11,0x12,0x20) { [W.K]::keybd_event($k,0,0,[UIntPtr]::Zero) }
foreach ($k in 0x20,0x12,0x11) { [W.K]::keybd_event($k,0,2,[UIntPtr]::Zero) }
'@ | Set-Content $ks
$null = RunNormal 'press' "powershell -NoProfile -ExecutionPolicy Bypass -File `"$ks`"" 15
Start-Sleep -Milliseconds 700
$vis3 = QuickVisible
Log "  quick window visible after the same keys from a normal-rights process: $vis3 (this only shows whether injected input from a lower integrity level works; a real key press on your keyboard is what counts)"
if ($vis3) { PressHotkey; Start-Sleep -Milliseconds 500 }

# ------------------------------------------------------------------ 4 optional Mac disk
if ($InspectMacDisk) {
  Log "`n=== 4. read-only inspect of a disk with an APFS partition ==="
  if (-not $apfsDisks) { Log '  SKIP: no disk with an APFS partition is plugged in' }
  foreach ($d in $apfsDisks) {
    Log "  totality-cli inspect --disk $d   (READ-ONLY: the program opens it for reading and never writes without --i-have-a-backup)"
    $o = & $cli inspect --disk $d 2>&1 | Select-Object -First 25
    $o | ForEach-Object { Log "    $_" }
    Pass "inspect --disk $d succeeded" ($LASTEXITCODE -eq 0)
  }
}

# ------------------------------------------------------------------ done
if (-not $KeepBlockRunning) { Stop-Process -Id $block.Id -Force -ErrorAction SilentlyContinue; Get-Process Totality -ErrorAction SilentlyContinue | Stop-Process -Force }
$env:APPDATA = $origAppData; Remove-Item Env:WEBVIEW2_USER_DATA_FOLDER -ErrorAction SilentlyContinue
Start-Sleep 1
Remove-Item $scratch -Recurse -Force -ErrorAction SilentlyContinue
if (-not $KeepBlockRunning -and -not $NoRestart) { Start-Process explorer.exe -ArgumentList "`"$exe`""; Log '  (started your normal, non-elevated Totality again through Explorer)' }
Log "`nDone. Report: $report"
Write-Host "`nReport saved to $report - tell Claude it is ready." -ForegroundColor Green
