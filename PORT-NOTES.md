# Port notes

Running log of decisions, surprises and open items for the Rust port (see `../apfs-reader/PLAN-rust-port.md`).

## Status by milestone (2026-10-23)

| # | State | Evidence |
|---|---|---|
| M0 | done | GNU toolchain (already installed; no global install). Workspace + `env.ps1` |
| M1 | done | `totality-cli inspect` output byte-identical to Python on 21/21 APFS images in `D:\VM` (2 non-APFS files rejected by both) |
| M2 | partly | Node codec round-trips every node of every tree on every image. **apfsck on a rewritten image not run** (needs the VM) |
| M3 | done vs Python | `tools/diff_py.py`: put of 1500 files (splits, multi-level) byte-identical to Python in default, unhashed (`-z`) and dir-stats images; 190 MB file identical |
| M4 | done | Power loss simulated at every commit write index restores the original blocks; truncated journals refused without touching the device |
| M5 | done vs Python | rm of file / folder / everything byte-identical to Python in all 3 modes (incl. dir-stats) |
| M6 | done | Session: push/pull/verify/overwrite, read-only guard, cancel before commit leaves all allocated blocks identical |
| M7 | done | Planner tests ported 1:1 (10) + end-to-end sync incl. conflicts, trash, folder removal |
| M8 | partly | Enumeration, partition table, GPT-APFS detection, volume paths work without admin and without any shell. **`RawDevice` read/write and `VolumeLock` have never run**: they need an elevated process, and no spare USB stick/VHD was used |
| M9 | done | Tauri 2 app; headless UI test in the real WebView2 via CDP (DnD, paste, conflict dialog, read-only guard, keyed job cards, appearance) |
| M10 | done | Sync dialog (preview/run), trash on delete, settings file (appearance persisted outside the webview) |
| M11 | **not done** | Only WinFsp detection. "Mount as drive" stays disabled and says so |
| M12 | partly | Portable zip (exe + `WebView2Loader.dll`). No installer, no signing |
| Search index | done | `totality-index` crate + service + UI. Index built by one catalog walk on connect, saved in `%APPDATA%/Totality/index\<volume-uuid>.bin`, reused when the container xid matches, patched after Totality's own writes. Unit tests, service test (patch after push/mkdir/delete, rebuild agrees, reconnect reuses file), UI test in WebView2, `totality-cli search` |
| E1 (PC drive index) | done | `totality-win/src/walk.rs` (parallel `read_dir` walk, skips reparse points / cloud placeholders / `$Recycle.Bin`, cancellable) behind a shared `IndexSource` trait in `totality-service` (`ApfsSource`, `WalkSource`). Saved per volume serial (`index\pc-<serial>.bin`), served at once on start while a rescan runs. Search scopes `This folder / This disk / PC drives / Everywhere`; Appearance panel has per-drive switches, Rescan, exclusions, hidden-files toggle. Evidence: 4 walk unit tests (junction not entered, exclusions, hidden, parent < child, cancel < 1 s), service test on a temp folder (search, rescan sees create/delete, second instance reuses file), 100k-file walk 1.08 M items/s (warm), UI test in WebView2 on this PC: C: 2,362,480 items first scan 45.6 s (cold), rescan 33.8 s, D: 162,697 in ~5 s, saved copy searchable immediately, Totality.exe 217 MB working set with both indexes loaded, search `report` over 2.4 M items 100 ms |
| E4.1-4.2 (fast search, sort, virtual list) | done | `totality-index`: one `memchr::memmem` scan over the NUL-separated folded-name blob finds candidates of the longest word (a hit cannot straddle two names); `search_sorted(query, SortSpec, limit)` returns `{total, hits}` ordered by rank / name / path / size / date / ext, both ways. Service `search_page`, Tauri command `search_page` (limit capped at 10 000, UI asks for 5000). UI: clickable column headers (asc, desc, back to relevance), virtual result list (only rows near the viewport are in the DOM), "N results · showing the first 5,000". Evidence: unit tests (every sort key both ways, `cmp_hits` agrees with the index order, memmem scan == full scan on 3000 generated names incl. removed items, NUL in a name, match across a name boundary rejected), service test on a temp folder, `#[ignore]` benchmark 1M synthetic names: median 18 ms, p90 33 ms, worst 82 ms (single letter `a`, 630k matches); WebView2 UI test on this PC (2.5 M items): 1,584,850 matches for `a` with 26 rows in the DOM, bottom row reachable, scroll to the middle renders rows 2489+, header sorts, 120 arrow-key presses keep the selection visible, `report` end to end 42 ms |
| E3 (live updates, watcher part) | done (USN part waits for E2) | `totality-win/src/watch.rs`: `ReadDirectoryChangesW` on the drive root (subtree, overlapped, 64 KB buffer) -> `Change::{Created, Removed, Modified, Renamed, Overflow, Lost}`. `totality-index` mutation API: `insert` (idempotent, refreshes meta), `set_meta`, `rename_move` (re-creates the item and grafts the subtree, so parent < child ids hold), `remove` (walks only the subtree), `merge`, `compact`, per-folder child lists + a lookup table for big folders. `totality-service`: the watch starts before the scan, events queue during it and are applied after the index is installed; batches of ~150 ms, <= 1000 changes per write lock, new folders are read outside the lock and merged, compaction when >20 % dead, index saved every 60 s while it changes, overflow/lost watch -> background rescan while the old index keeps serving. Evidence: index unit tests (idempotent insert, delete + re-create, folder rename with children, move to a higher-id parent, compact, merge, 3000 inserts in one folder, find 3.5 us in 300k items), watcher test (create / modify / rename pair / remove, nested paths), service test on a temp folder (create, rename, resize, delete, nested folder created / renamed / deleted, folder moved in from outside, 2000-file burst), real C: drive through WebView2: create 176 ms, rename 154 ms, delete 166 ms until a search reflects them; 100k files written in 34 s were all searchable 0.46 s after the last write, their deletion 0.17 s after; Totality.exe working set 239 -> 256 MB over the burst; idle CPU 0.05-0.36 % of a core over 30 s |
| E2 (NTFS fast scan) | done, elevated paths run on this PC | `totality-win/src/ntfs.rs`: opens the volume (`\\.\C:`) read-only (`GENERIC_READ`, share all), `FSCTL_GET_NTFS_VOLUME_DATA`, reads record 0 (`$MFT`), decodes its data runs, streams the whole `$MFT` in 8 MB chunks (reader thread + `sync_channel(2)`), and a `Collector` parses every file record (update-sequence fixups, `$STANDARD_INFORMATION` mtime/attrs, `$FILE_NAME` names of namespaces 0/1/3 incl. hard links, unnamed `$DATA` size, extension records merged into their base in `finish`, extension records of record 0 extend the run list). `finish` walks down from record 5 so parent ids < child ids, with the walk's own `Rules` (root excludes, name/path excludes, hidden), skips metafiles (<24), stale parent sequence numbers, orphans and doubly-claimed folders, and does not enter reparse points / `RECALL_ON_DATA_ACCESS` folders. Service: `WalkSource::full_scan` tries it when `index.ntfs` (default on) and the process is elevated and the root is a drive root; any error falls back to the walk with a note; `scan_method` (`walk` / `ntfs-mft`), `scan_ms` and `scan_note` in the pipe `status`, diagnostics, About and Copy diagnostics; Settings > Search index switch. `totality-cli ntfs-compare <drive> [--leak-check]`; `tools/admin-check.ps1` step 2b. Evidence: 15 unit tests on synthetic 1024- and 4096-byte records (run lists, fixups, namespaces, resident / non-resident / stream data, hard links, extension records before and after their base, orphans, stale sequence, deleted records, junction not entered, EA folder entered, exclusions, hidden off, cancel, garbage-input fuzz, chunk plan, `$MFT` extension pieces); service test of the walk/NTFS choice; this PC's shell was elevated, so on the real volumes: C: 2,505,743 items, **NTFS scan 8.5-9.3 s** (read 2.9 s, parse 0.6 s, assemble 3.7 s, 2.6 GB read, 2,676,992 records, 0 torn) vs walk 24-39 s, **item sets identical** (other runs differed by 1-12 files created during the scans), 2,000 sampled common paths equal in size, mtime and attributes; D: 162,697 items in 1.5 s, identical; working set 6 -> 212 MB for a 292 MB index; 20 cancelled scans: handle count 125 -> 125, slowest cancel 48 ms; service level on D: `scan_method` = `ntfs-mft`, and `walk` with `index.ntfs=false`, same item count. One bug found only by the real run: on disk `$STANDARD_INFORMATION` bit `0x40000` means "has extended attributes" (git / WSL folders), not cloud `RECALL_ON_OPEN`; treating it as a placeholder left 8,500 items out. |
| E5 (hotkey, tray, quick window) | done, tray menu by hand only | Official plugins `tauri-plugin-global-shortcut` + `tauri-plugin-single-instance` and tauri's `tray-icon` link fine with the lld recipe (no raw `RegisterHotKey` needed). `app/src-tauri/src/appshell.rs`: hidden `quick` webview (`index.html?mode=quick`, frameless, transparent, always on top, 760x480) shown on the monitor under the mouse and hidden on focus loss; tray icon (left click toggles the main window; menu Search / Open Totality / Rescan indexes / Quit); closing the main window hides it to the tray (`app.close_to_tray`, default on once the hotkey is registered); `--background` and `--search <q>` (parsed in `totality-service/src/cmdline.rs`, handed to the running instance by the single-instance plugin); start with Windows = `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value `"<exe>" --background` (`totality-win/src/autostart.rs`, no elevation). Quick mode in `app/ui/appshell.js`: Up/Down, Enter open, Ctrl+Enter show in Totality (main window), Shift+Enter Explorer, Ctrl+C copy path, Alt+Enter Properties, Esc, own right-click menu. Settings: Appearance panel > Background (hotkey capture, close to tray, autostart). Evidence: `cmdline` unit test; WebView2/CDP + real key injection on this PC: Ctrl+Alt+Space shows the quick window in 48-94 ms (12 presses), in front, search box focused, a second press hides it in 40-80 ms; an invalid shortcut is rejected with a message, a valid one registers; autostart writes and removes the Run value; a second launch exits and leaves one process, `--search a b` opens the quick window with the text, a plain second launch shows the main window; closing the main window keeps the process; the key handlers map to open / block / explorer / properties / copy; `show_in_main` reaches the main window; `quit_app` ends the process |
| E6 (query endpoint, CLI, Flow Launcher plugin) | done, plugin not run inside Flow Launcher | `totality-win/src/pipe.rs`: named-pipe server `\\.\pipe\totality-search-v1` (security descriptor = current user only, `PIPE_REJECT_REMOTE_CLIENTS`, 8 clients, 5 s read/write timeouts, 64 KB request cap) and client. `totality-service/src/api.rs`: ops `search` (scope everywhere / pc / mac / location, sort, limit <= 1000) / `status` / `open` / `reveal` / `show` / `showitem`, 2 MB answer cap, 50 requests/s token bucket, `open` / `reveal` / `showitem` only for paths in the index. `totality-cli search --pipe [--json] [--limit] [--scope] [--sort] [--desc] QUERY` (exit 0 / 1 / 2 = found / none / Totality not running). `integrations/flow-launcher/` (plugin.json, main.py, icon, README, `test_main.py`). Evidence: 5 Rust integration tests on a unique test pipe (search / sort / limit / status, window hooks, 11 kinds of bad input, 70 KB request, an idle client, 6 parallel clients, shutdown and name reuse, second server on a used name refused, rate limit); 6 Python tests; live on this PC with the real app: CLI exit codes 2 / 0 / 1, `--json`, `--scope pc --sort size --desc`; oversized, garbage and non-object requests answered with errors and the app kept answering; 200 requests in a burst: 150 refused, bucket refills after a pause; `search` over 2.5 M items through the pipe in 3 ms (in-process), `python main.py` end to end 111-140 ms including interpreter start |
| E7 (settings, diagnostics, docs, packaging) | partly | One **Settings** dialog (gear button, five tabs: General, Search index, Background, Appearance, About) replaces the Appearance popover; General adds the default search scope and the result limit (`settings.json` key `search`); About shows version, administrator state, memory (working set), the data folder with an Open button, one block per index (items, memory, last scan duration and time, live updates on/off, removed items waiting, last error), *Copy diagnostics* and *Restart as Administrator*. Service `diagnostics()` + Tauri commands `diagnostics`, `open_data_folder`; `Index::memory_bytes`; per-slot scan time / last error / live flag. `tools/package.ps1` builds `dist\Totality` + `dist\Totality.zip` (Totality.exe, WebView2Loader.dll, totality-cli.exe, integrations\, README). README: one "Search everything" chapter with the syntax table, admin vs non-admin, hotkey / tray, pipe and Flow Launcher, test and benchmark commands. Evidence: service test for the diagnostics (items, memory, scan time, live flag, error after the folder vanished), WebView2/CDP test of the dialog (tabs, saved defaults, restart applies them, About + clipboard report, Esc / Done) with screenshots. Not done from the plan's E7 list: a settings page for the per-index exclusion of Mac disks, "Match path by default" and "Highlight matches" (those features do not exist), the 5M-item memory measurement, the owner walkthrough on a clean machine |
| E4 rest (syntax, folder sizes, content, highlights, saved searches) | done | `totality-index/src/query.rs` (new module): modifiers `case: ww: regex: path: diacritics:` and their `no` forms (standalone = following terms, prefixed = one term), `regex` crate with size limits and a readable error, path matching with `/` or `\` (a one-pass "this item or a folder above has the word" mark settles single words, and rules out items for multi-part paths before any path is built), `attrib:` (hidden / system / read-only kept per item and saved in the index file's flag byte), size and date ranges with year / month / day periods, `len:`, `parent:` / `infolder:` (a drive in the path limits the search to that drive), `dm:`. Folder sizes: `compute_folder_sizes` after every scan (one reverse pass), kept right by inserts, removals, resizes, moves, merges, compaction and save / load. Highlight ranges from `Query::highlight` (character offsets). Service: `content.rs` (content search job, 4 threads, UTF-8 / UTF-16 / binary skip / 64 MB cap, candidate caps 5,000 / 100,000, cancel, `search:content` events), `search_page` returns `error`, `content_job`, `ranges`. UI: syntax help popover, "In files" toggle, saved + recent searches (star), `<mark>` highlights, error text instead of results, content progress. Evidence: 13 new index unit tests (every modifier positive and negative, regex errors, path with both separators, attributes, ranges, parent / infolder, folder-size deltas through every mutation, highlight, parse edge cases, fast scan == full scan, path shortcut == real paths), 5 new service tests (syntax on a walked folder incl. live folder sizes, content search on UTF-8 / UTF-16 / binary / 65 MB files / cancel / caps), `decode_text` test; 1M-name benchmark: median 21-26 ms, `report` 24 ms, `regex:` 41 ms, `path:report` 40 ms (was 745 ms before the one-pass mark), `report/photo` 333 ms worst case where every name matches, `diacritics:` 30 ms; WebView2 test of 32 behaviours on the real C: drive (help, highlights, regex + errors, parent / infolder / size / date / attrib / len / case / ww / path, folder sizes, content search incl. the toggle and the refusal, saved / recent, live folder growth) with screenshots |
| M13 | owner | See `../apfs-reader/PLAN-rust-port.md` section 9 |

## Decisions

* GNU toolchain with portable MinGW (`C:\mingw64`), because the MSVC Build Tools are not installed.
* Tauri 2 chosen by the owner. No Node build step: the UI is static HTML/JS served from `app/ui`.
* Tauri windows are created with `dragDropEnabled: false`: on Windows the webview's native file-drop handler
  replaces HTML5 drag-and-drop. Drag between locations inside the window (the core of the design) wins; dropping
  files from Explorer onto the window is therefore not supported.
* App commands are `#[tauri::command(async)]` so slow disk calls never block the UI thread. One APFS volume is one
  mutex: listing a folder on a disk waits while a transfer to that disk runs.
* Disk-to-disk copies are staged on the PC (`%APPDATA%\Totality\stage-<pid>`), then pushed.
* Sync timestamps for conflict names/trash are UTC (Python used local time). They are only labels.
* `Fs::read_file` refuses macOS-compressed files (bsd flag 0x20) with `Unsupported`; Python only refused in `pull`.
* Errors cross the boundary as `{kind, message}`: Unsupported, NeedsAdmin, DiskBusy, VerifyFailed, NoSpace,
  ReadOnly, Cancelled, NotConnected, Io, Apfs.

## Surprises

* Chunk-info entries are stamped with the **container** xid (checkpoint xid), not the volume xid. The plan's
  section 5.4 only mentions volume xids; found by byte-diffing against Python.
* GNU `ld` 2.40 from the installed MinGW aborts (`ldlang.c:527 compare_section`) when linking the Tauri exe.
  Workaround in `build-app.ps1`: link with the lld shipped in the rustup toolchain.
* The GNU build of the Tauri exe links `WebView2Loader.dll` dynamically: ship it beside the exe.
* Git-bash rewrites a lone `/` argument to `C:/Program Files/Git/`; run the CLI with `MSYS_NO_PATHCONV=1` or from
  PowerShell when passing volume paths.
* A test image copy plus the `.undo` journal live next to the image; the tests delete them.

## Search index notes

* Matching ignores case, Unicode normalisation and accents (names are stored NFD, case-folded, combining marks removed; `diacritics:` brings accents back). This changed with E4: before it, accents counted.
* A Mac writing to the disk while Totality is connected is not noticed until the next connect (xid check then triggers a rescan).
* Never run against the real disk during development; tests use image copies.

## PC drive index notes (E1)

* Settings: `settings.json` key `index = {pc_drives: ["C:"], exclude: ["node_modules", "D:\\Backups"], include_hidden: true}`.
  `pc_drives` unset = every fixed drive (USB drives are off until switched on). A name excludes that folder anywhere, a path
  excludes it with everything below it.
* A walked drive has no change counter, so every start rescans (stamp = current time) and serves the saved copy meanwhile.
  While Totality runs, changes are applied live (E3 below); changes made while Totality was closed are found by that rescan.
* Live updates, not verified: the buffer-overflow rescan path (`Change::Overflow`) was never triggered, not even by the 100k
  burst; 8.3 short names reported by Windows are resolved to long names (`long_rel`) but no test produces one; a
  drive that is unplugged while watched ends in `Lost` -> rescan error, not tried with a real device; the index is not
  saved on exit (only every 60 s while it changes), so the last minute of changes is re-found by the next start's rescan;
  there is no periodic verification scan yet; one folder with many tens of thousands of direct children costs one
  lookup table per update batch.
* Search over 2.4 M items takes ~100 ms (linear scan); the memmem rewrite is E4.1.
* Not verified: the Mac-disk index path after the trait refactor was only compiled, because `D:\VM\*.img` is absent on this
  machine so its service tests skip; removable-drive plug/unplug handling of
  index slots was not tried with a real device; folder sizes are 0 for walked folders (E4.7).

## App shell notes (E5)

* Not verified: the tray icon and its menu were never clicked (no way to drive the notification area from here); the code
  builds and the app runs with it, nothing more. Sleep/wake and monitor changes were not tried. The quick window's
  right-click menu is a shorter menu than the main window's (Open, Open folder in Totality, Show in Explorer, Copy path,
  Properties), not the full Explorer shell menu. Enter / Shift+Enter really launching a file or Explorer was not exercised
  (the key mapping was tested with the page functions replaced; the commands behind them are the existing, tested ones).
* Memory with every window hidden is above the plan's "index + ~60 MB": Totality.exe holds the indexes (about 240 MB, more
  while a rescan runs) and the two WebView2 instances with their 8 processes take 400-500 MB even with WebView2's low
  memory target requested for hidden windows (that saved about 80 MB). Dropping the main webview while it is hidden would
  cut it further; not done.
* Windows only lets a background program take the foreground in some situations: the quick window borrows the input
  queue of the current foreground thread (`totality_win::force_foreground`). Before that, one of four hotkey presses showed the
  window without keyboard focus; afterwards all of them had it. While it grabs focus, a keystroke meant for another
  program can land in its search box.
* The hotkey is a plain global shortcut: if another program owns the combination, registering fails and the Appearance
  panel says why.

## Query endpoint notes (E6)

* Deviation from the plan: the pipe is a **byte-mode pipe with newline-framed JSON** (one line in, one line out), not
  message mode. Message-mode pipes cannot be read in one go by `open(r"\\.\pipe\...", "r+b")` in Python for answers longer
  than the read size; line framing works the same for every client.
* Deviation from the plan: `Totality.exe --search "<q>"` keeps meaning "open the quick search window with this text" (E5);
  printing results lives in the console binary: `totality-cli search --pipe ...`.
* The pipe's access list (only the current Windows user) and `PIPE_REJECT_REMOTE_CLIENTS` were reviewed, not tested: a
  second Windows user or a remote client cannot be simulated here.
* The Flow Launcher plugin was never loaded by a real Flow Launcher (not installed here); its JSON-RPC shapes follow the
  documented Python plugin format and were exercised only with `test_main.py` and by running `main.py` the way Flow does
  (one JSON argument, one JSON object on stdout).
* A request with no trailing newline is read until the client closes its end; an idle client holds one of the 8 pipe
  instances for at most 5 s.

## Elevated Totality (checked with `tools/admin-check.ps1` in an administrator shell, 2026-10-26/27)

* Totality started elevated: the search pipe answers elevated and normal-rights clients (a task with a limited token), the status
  reports `admin: true`, C: indexes in 28-37 s with 2,498,895-2,499,093 items (a normal-rights scan found 2,372,755: admin
  reads folders a normal user cannot), Ctrl+Alt+Space shows and hides the quick window (key presses injected from an elevated
  shell and from a normal-rights process both worked).
* Found by it: the single-instance plugin's hand-off (a window message) does not get from a normal process to an elevated
  one, so `Totality.exe --search x` launched with normal rights silently did nothing against an elevated Totality. A second launch
  now hands its request over the query pipe first (`appshell::hand_over`, ops `show` / `showmain` / `status`), which works
  across the elevation boundary; the plugin still guards the start when the pipe is not up yet. Tested non-elevated
  (one process, quick window opens); the elevated case is re-checked by the same script.
* The same run found a pipe race (the server disconnected before a slow client had read its answer) and a watcher race
  (changes made right after `watch()` returned were lost); both fixed with regression tests.
* NTFS journal probe (read-only, C: 476 GB, MFT 2.55 GB, journal 32 MB): listing all 2,415,573 records took 13.3 s
  (182k records/s), D: 162,768 records 3.4 s. A journal listing gives names and parents but no sizes or dates, so E2
  reads the raw `$MFT` instead (C: whole scan 8.5-9.3 s, see the E2 row).

## Python behaviour kept on purpose (no bug found)

No Python bug was found during the port; nothing has been changed in `legacy-python/` apart from moving it.

## Not verified / open

* Reported by the owner (December 2026): a real APFS USB stick written with this program was then plugged into a Mac
  and worked fine. macOS version, the operations done and a First Aid (`fsck_apfs`) result are not recorded.
* apfsck and the Linux kernel driver were **not** run against anything the Rust code wrote (VM not started). The
  evidence is byte-identity with the Python writer (which passed apfsck) plus structural self-checks and fuzzing.
  Run `legacy-python/dev_oracle.py fsck` on images produced by the CLI before trusting it on a real disk.
* Fuzz (section 8.2.8) is a seeded in-process fuzz with structure check + content read-back after each batch; it is
  not apfsck-validated and not `cargo-fuzz`.
* USB plug/unplug refresh (`locations:changed` from `WM_DEVICECHANGE` + `RegisterDeviceNotification`) is implemented
  but was not exercised with a real device.
* "Restart as Administrator" (`ShellExecuteW runas`) is implemented, not exercised.
* Parallel hash verification (`rayon`) was not added; verification is serial (the USB stick is the bottleneck).
* Image sizes 64 MB..30 GB, 512-byte-sector host devices, journal truncation at *every* byte (sampled instead):
  not covered.
* Gaps from plan section 12 still open: decmpfs, xattrs, multiple volumes, Windows reserved names/long paths when
  pulling, hard links/clones, rename.

## Owner checklist for the search features

1. **First run.** Start `Totality.exe`. It indexes your fixed drives in the background (C: about 30-45 s for 2.4 M files); the
   status line shows progress and the search box already works on what is saved from the last run. Nothing needs admin.
2. **Hotkey.** Ctrl+Alt+Space opens the quick search window. Change it in Settings > Background (click the button, press
   the keys). If another program owns the combination the panel says so. Closing the main window keeps Totality in the tray;
   the tray icon's menu has Quit.
3. **Start with Windows.** Settings > Background > Start with Windows (starts hidden in the tray, your own rights).
4. **Admin / NTFS fast scan.** Settings > About > *Restart as Administrator* (UAC prompt; Totality never elevates by itself).
   Elevated, NTFS drive roots are read from the `$MFT` (C: about 9 s instead of 25-40 s); the switch *Use the NTFS fast
   scan when running as administrator* in Settings > Search index is on by default. Not elevated, not NTFS, or switch off:
   the drive is walked as before. About shows `last scan 8.6 s, NTFS fast scan` per drive (and a grey note when the fast
   scan was tried and failed); the pipe `status` answer has `scan_method` per index (`ntfs-mft` / `walk`). To check it:
   run `.\tools\admin-check.ps1` from an administrator PowerShell and read `dist\admin-check-report.txt`, or
   `totality-cli ntfs-compare C:` (item sets, sizes, times and attributes against a walk). Antivirus can slow a raw volume read.
5. **Flow Launcher.** Copy `integrations\flow-launcher` to `%APPDATA%\FlowLauncher\Plugins\Totality`, restart Flow Launcher,
   type `b report`. Totality must be running. (The plugin was never loaded by a real Flow Launcher here.)
6. **Command line.** `totality-cli search --pipe report ext:pdf`; `Totality.exe --search report` opens the quick window.
7. **Bug reports.** Settings > About > Copy diagnostics.
8. **Known gaps.** No USN-journal live updates (changes while Totality is closed are found by the rescan); no regex / path / modifier syntax, folder sizes,
   content search, match highlighting or saved searches (E4 rest); the tray menu and a real Flow Launcher were never
   driven by hand; memory with every window hidden is about 700 MB (indexes + two WebView2 instances).

## Questions for the owner

1. Run section 9 step 1 yourself: elevated shell, `totality-cli inspect --disk 2` (read-only). It is the first real test
   of `RawDevice`.
2. Do you want a bundled WinFsp MSI + real mounting (M11), or is browse/copy enough?
3. Signed installer or the portable zip?

## Preparing the libraries for publication (December 2026)

* Hostile input: damaged-disk tests for APFS, exFAT, FAT and NTFS; the crashes they found were fixed.
* Undo journal: new format with checksums and the identity of its volume; the old format is still read. A failed flush
  is now an error. **Not yet retried on a real disk after this change.**
* NTFS and exFAT now refuse structures that cannot be true. **Not yet retried against volumes made by Windows**
  (`tests/ntfs_vhd.rs`, `tools/ntfs-vhd-check.ps1`).
* Transfers, trash and ignore rules moved to `totality-transfer`.
* Origins: `crates/totality-fs/src/upcase.bin` matches the up-case table of the exFAT specification (checksum
  `0xE619D30D`). A search of the sources found no mention of GPL filesystem code being used; the author should confirm
  that nothing was copied from such projects before publishing.
* Still open before the repository can be public: choose the application's licence; decide about the personal e-mail
  address in older commits; keep `PLAN.md`, `.cargo/` and `mockups/` out.
