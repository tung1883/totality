# Development

## Layout

| Path | Contents |
|---|---|
| `crates/totality-core` | Disk format: checksums, name hash, B-trees, space manager, volume, filesystem, undo journal |
| `crates/totality-transfer` | Copies to and from a volume, with progress, cancel and verification (`Session`). Trash, ignore rules, and reads during a copy |
| `crates/totality-index` | File name index and query engine (flat arrays, substring scan, sort, live updates) |
| `crates/totality-sync` | Two-way synchronization: planner and executor (the state file is JSON, compatible with the Python tool) |
| `crates/totality-win` | Windows only: list of disks, partition data, volume lock and dismount, raw I/O, administrator rights, device change events, WinFsp detection, PC drive walk and change monitor, named pipe, automatic start. It does not start a shell |
| `crates/totality-service` | Application logic that does not depend on a framework (locations, transfers, delete and trash, sync, settings, search indexes, query endpoint API) |
| `crates/totality-cli` | `disks`, `inspect`, `ls`, `get`, `put`, `rm`, `search` (also `search --pipe` to a Totality that runs) |
| `app/src-tauri`, `app/ui` | Tauri 2 shell and the HTML and JS user interface |
| `integrations/flow-launcher` | Flow Launcher plugin (Python, standard library only) |
| `tools/package.ps1` | Makes the portable package `dist\Totality` and `dist\Totality.zip` |
| `tools/diff_py.py` | Compares the results with the earlier Python version (the images must be identical byte for byte). This repository does not include that code |

## Build

This computer has no MSVC linker. Thus all builds use the GNU toolchain:

```powershell
. .\env.ps1                    # GNU toolchain + MinGW on PATH for this shell only
cargo build --release          # CLI and libraries
.\build-app.ps1 -Release       # the Tauri app (links with rustup's lld: GNU ld 2.40 crashes on the resources)
cargo test --release           # needs disk images, see below
```

The application needs `WebView2Loader.dll` adjacent to `Totality.exe`. The build puts it in `target/release`. It also needs the WebView2 runtime, which current Windows 10 and 11 versions include with Edge. `.\tools\package.ps1` builds the two programs. Then it puts `Totality.exe`, `WebView2Loader.dll`, `totality-cli.exe`, `integrations\` and this file into `dist\Totality` and `dist\Totality.zip`. Close Totality first, or you get the message "file in use".

## Tests

Some tests read `*.img` files from `APFS_TEST_DIR` (default `D:\VM`). If the files are missing, these tests **fail**. To ignore them, set `APFS_SKIP_IMAGES=1`. The tests write only to temporary copies. On Linux, `tools/make-test-images.sh` makes the images (it needs `apfsprogs`). If you set `APFS_KEEP_DIR`, the tests keep the images that they write. Then `tools/check-images.sh` examines them with `apfsck`.

* `cargo test --release`: unit tests, edge cases and fuzz tests. Also node round trips on all images, and crash and recovery at each write of a commit. Also session (verification, cancel), sync and service (all transfer directions).
* `python tools/diff_py.py D:/VM/d_default.img`: do Python and Rust make identical images for the same puts and removes?
* `cargo test --release --workspace --exclude totality-app`: the full workspace without the application (GNU `ld` cannot link the test program of the application). The search tests need no images. They walk and monitor temporary folders, and they test the query endpoint, live updates and diagnostics.
* `python integrations/flow-launcher/test_main.py`: the plugin. One live test runs only while Totality runs.
* Performance tests are slow and thus have `#[ignore]`. Run them after you change the index or the walk:

      cargo test --release -p totality-index -- --ignored search_1m --nocapture     1M names, median must stay < 50 ms
      cargo test --release -p totality-win -- --ignored walk_100k --nocapture       100k files walked (items per second printed)
      cargo test --release -p totality-recover --test perf -- --ignored --nocapture  recovery: signature search and NTFS scan

  Recovery measurements (release build, in-memory images, 22 Dec 2026):

  | what | result |
  |---|---|
  | signature search over a formatted 256 MiB disk of 100 PNGs, whole free space read per hit (before) | 11,796 MiB read (46x the disk), 3.3 s |
  | the same with a read window that starts at 1 MiB and grows fourfold (after) | 356 MiB read (1.4x), 0.28 s; the default test `carving_does_not_read_far_more_than_the_disk` keeps it under 3x |
  | NTFS scan, 200,000 files in 1000 folders, file table in 100 or in 140 pieces | 245 ms either way |
  | NTFS scan, one file of 4 million clusters plus 100,000 one-cluster files | 180 ms; the file alone 2.6 ms (40 million clusters: 25 ms) |

  The NTFS numbers show that run lookups and the per-cluster rating count are not bottlenecks (a file table record holds about 140 runs
  at most), so neither was changed.

  Read-ahead in the whole-volume search (`how_much_could_read_ahead_hide`): parsing costs 1.86 ms per MiB (536 MB/s), so the most a read-ahead
  can hide, against a disk reading at the given speed, is: HDD sequential 1.28x, HDD in the scan's jumping order 1.13x, SATA SSD 1.93x, NVMe
  1.18x. It was built (a `prefetch` hint on `Source`, honoured by `RawFile`, given by `scan_deep` and the signature search) because the SATA SSD case
  clears the 1.3x gate. Not measured: a cold physical disk (the OS cache hides it on this machine). On the cached lab images the scans did not
  get slower (33 ms and 19 ms for a deep scan of 128 MB). RAID detection (5 disks, RAID 6, 128 MB each, 35,640 settings): 34 s with only a
  signature test of the start, 5.9 s with the start test, then a check that the parity matches the data, then scoring; run with
  `TOTALITY_RAID_TRACE=1` to see where the time goes.

  What was checked on real volumes (lab disks made by Windows and macOS, `LAB_DIR`) and what only on images built in memory (`testkit`):

  | feature | real volumes | built in memory only |
  |---|---|---|
  | signature search, new file types | lab totals unchanged | the types' own formats |
  | `INDX` slack | `ntfs-streams` lab disk (`streams-and-slack`: 300 files in one folder, 200 deleted, 150 new files taking over the freed records): of 203 deleted names, 53 come back with identical data from their records and 143 more by the name left in the folder's index; 7 are not found; no name that never existed is listed. The first version of the parser found none of the 143: real NTFS overwrites the first 16 bytes of a dropped entry with the end marker, so its header is gone and only the key is intact. Entries are now judged by their key | the parser, its refusals, its damage handling |
  | `$LogFile` images | on the same disk the log holds 38 index pages and 2 whole file records; they add no name beyond what records and slack give, and no false item (every listed name existed). Coverage by the log alone is not shown | the carving |
  | NTFS alternate data streams | `ntfs-streams`: all 10 streams of live and deleted files identical (small resident ones and 20–50 KB ones in clusters); not listed unless `--streams` | the parser, damage cases |
  | FAT1/FAT2 choice | zeroing half of FAT1 on the three lab FAT32 volumes: same files, and without the choice the result differs | the rules |
  | boot sector copies | zeroed first sector on NTFS, FAT32 and exFAT lab volumes: same files | NTFS |
  | NTFS compressed files | `ntfs-compressed` lab disk (`compact /c`, 17 files deleted): 17 of 17 identical, 4 of them really LZNT1-shrunk (31–37% of their size); the decoder also against ten streams made by Windows' compressor | run lists, units and damage cases |
  | RAID 5, RAID 6, detection | arrays built by a separate script from `ntfs-real.vhd`: settings found, 45 of 45 manifest files identical with two of five disks missing | every layout, every one and two lost disks, delay, offset, JBOD |
  | sector lists | NTFS, FAT32, exFAT, APFS lab volumes: the sectors equal what recovery writes for 114 files, and are the original file for 111 of them (the other three are fragmented FAT files, whose chain FAT forgets) | every driver with a builder |
  | RAID 6 placement | as md's source describes it (from memory of that source) | the reference splitter in the test follows the same description, so it cannot catch a misreading of it |

## Demo disks for looking at recovery

`tools/lab/make-demo.ps1` (elevated PowerShell) makes two virtual disks whose files look like something, for trying the Recover screen by hand:
`demo-computer.vhd` (NTFS, 192 MB: landscape pictures with a caption, letters, PDFs, a Word file; about half deleted, then a large newer file written
over part of the freed space, and a folder whose deleted names only its index still remembers) and `demo-camera.vhd` (exFAT, 128 MB: a DCIM folder of
photos, 40% deleted, nothing written afterwards). On the computer disk the deleted files come out as: 10 recoverable (byte-identical), 1 partly
overwritten, 3 overwritten, 2 gone (their record was reused), 46 names only. Choose the `.vhd` with "+ Image or RAID set…". Details that matter if the
script is changed: the data must be flushed before the delete (`Write-VolumeCache`); the newer data must be ONE file (many small ones reuse the records of
the deleted files, which then vanish); and NTFS delete notifications (TRIM) are switched off for the run and put back after, because a virtual disk
zeroes what Windows reports as freed.

## The recover screen

`app/ui/recover.js` (the screen), `recoveryview.js` (its logic: modes, group tags, select all, windowing, health, destination, strip cells; no DOM, tested with node),
`recoveropts.js` (form -> scan options). Markup and style are in the `#ovRecover` part of `index.html`. The service calls (`crates/totality-service/src/recover.rs`,
registered in `app/src-tauri/src/main.rs`): `recover_scan_start_with`, `recover_list` / `recover_pick` (groups, counts, pages, "select all that match", optional byte
range from the strip), `recover_size`, `recover_dest_check`, `recover_probe_start` (places, check, picture of one file), `recover_hex_start`, `recover_map_start`
(strip), `recover_sectors_start`, `recover_volumes_start` (the quick list: partitions with their file system, nothing about the files), `recover_health_start` (the health check of the volumes of a disk, one after the other, with `recover:health` steps and `recover_cancel`), `recover_versions_start`, `recover_raid_detect_start`, `recover_image_start`, `recover_save_scan` /
`recover_load_scan` (a `.scan` file with `<file>.source.json` beside it), `recover_copy_start`. Tests: `app/ui/test/recoveryview.test.mjs`, `recoverwiring.test.mjs`
(every element id, service call and event the script uses exists), and the service tests in `crates/totality-service/tests/recover.rs` on the lab disks.
The screen itself has no automated test; it is checked by hand (a list of what to click is in the commit that added it).
Found while testing: for a RAID set the volume starts at a partition inside the array; sector lists and hex now add that start (`volume::open_raid_based`).

## Command line

```
totality-cli disks
totality-cli inspect --image X.img            (or --disk N [--partition P], elevated shell)
totality-cli ls  --image X.img /folder
totality-cli get --image X.img /folder/file local-copy
totality-cli put --image X.img local-folder /dest        (writes the image)
totality-cli rm  --image X.img /folder/file              (writes the image)
totality-cli search --image X.img report ext:pdf         (indexes the volume, prints matches)
totality-cli search --pipe report ext:pdf                (asks a RUNNING Totality: all PC drives and Mac disks)
```

CAUTION: Make a backup before you write to a physical disk. A write can cause loss of data. To write with `--disk`, you must also give `--i-have-a-backup`.
