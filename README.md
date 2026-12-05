# Totality (Rust)

Totality is a Windows application that reads and writes Mac disks (APFS). It does this without a VM and without a driver. In the application, you can browse, copy, delete and synchronize files between PC folders and APFS disks. You can use drag and drop. WinFsp (a drive letter) is optional, and this version does not include it.

Totality also finds file names quickly on **all PC drives and all connected Mac disks**. It keeps an index that stays current. A global hotkey opens a small search window from all programs. A local query endpoint serves a command line tool and a Flow Launcher plugin. Refer to "Search everything".

Limits of the scope: Totality works with APFS volumes that have one checkpoint, no encryption and no snapshots. It finds all other types (encrypted, sealed, with snapshots, Fusion, very large containers). Then it refuses them with a clear message and writes no data.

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

## CLI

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

## Search everything

When Totality starts, it indexes the file names on your fixed PC drives. This does **not need administrator rights**. You can add USB drives in Settings. Totality also indexes each connected Mac disk. It keeps the index current while it runs.

* **Scope.** The scope button adjacent to the search box selects `This folder`, `This disk`, `PC drives` or `Everywhere`. In Settings > General, you set the first scope and the maximum number of results (up to 5000). The status line shows the total number of matches. You can search the saved index of a drive immediately, while Totality scans the drive again.
* **Results.** Click a column header to sort by name, folder, date or size. Click it again to reverse the order. Click it a third time to sort by relevance. The list can scroll smoothly through thousands of rows.
* **Current data.** New, renamed, changed and deleted files show in approximately one second (one change monitor for each drive). A scan at start finds the changes that occurred while Totality was closed. A walk of 2.4 million files takes approximately 25 to 45 s. If you start Totality as administrator (Settings > About > Restart as Administrator), it reads the file table of NTFS drives. Then the same 2.4 million files take approximately 9 s. You can set this function to off in Settings > Search index.
* **Settings** (gear button):
    * General: search defaults, Quick access.
    * Search index: drives, rescan, folders to ignore, hidden and system files.
    * Background: hotkey, tray, start with Windows.
    * Appearance.
    * About: versions, memory, one line for each index, data folder. *Copy diagnostics* (for a bug report) and *Restart as Administrator*.

### Search syntax

The `?` button adjacent to the search box shows this table. If you write more than one term, a result must agree with all of them.

| Write | Matches |
|---|---|
| `report invoice` | names that contain the two words, in any order and any case. Accents do not count (`cafe` finds `Café`) |
| `"annual report"` | the exact phrase (a term in quotes is always text, not a keyword) |
| `img_*.jpg`, `no?es` | `*` is any number of characters, `?` is one character. The full name must agree |
| `ext:pdf`, `ext:jpg,png` | extension (use commas for more than one) |
| `size:>10mb`, `size:1mb..4gb`, `size:=0` | size (`b kb mb gb tb`). The size of a folder includes all of its contents |
| `date:2026-05-05`, `date:2026-05`, `date:>2026-01-01`, `date:2025-03..2025-06` | modification date: a day, month or year. A range includes its two ends (`dm:` is the same) |
| `len:>40`, `len:5..10` | length of the name in characters |
| `folder:` / `file:` | only folders / only files (`folder:docs` also needs `docs` in the name) |
| `attrib:h`, `attrib:hs`, `attrib:!r` | hidden, system, read-only, `d` for folder. All letters must be true. `!` or `-` reverses the next letter |
| `parent:docs/work`, `infolder:docs` | items directly in that folder / items at all levels in it (a drive such as `C:\Users\me` limits the search to that drive) |
| `regex:^img_\d+`, `regex:"a b"` | a regular expression on the name (use quotes if it has spaces). It ignores case unless `case:` is on. An incorrect expression shows its error |
| `path:docs`, `docs/work`, `docs\work` | the full path. A term that contains `/` or `\` is automatically a path match |
| `case:Foo`, `ww:test`, `diacritics:café` | case must agree, whole word (letters, digits and `_` are word characters), accents must agree |
| `nocase:`, `noww:`, `noregex:`, `nopath:`, `nodiacritics:` | set a modifier to off again |
| `content:"some text"` | text in the files, refer to the text below |

If you write a modifier alone (`case: report .txt`), it applies to all the terms after it. If you write it before a term (`case:Report`), it applies only to that term.

**Search in files.** `content:text` opens the files that agree with the other terms, and shows the files that contain the text. The *In files* button uses the plain words of your search as the text. This search ignores case. The status line shows the progress, and matches show while the search continues.

The search reads UTF-8 and UTF-16 (with a BOM). It ignores files that look binary. It reads a maximum of 64 MB from each file. First, limit the files with a word, `ext:`, `parent:`, `size:` or `date:`. Without such a condition, the search does not start on more than 5,000 files. With a condition, the maximum is 100,000 files. A new search cancels the search that runs. Totality does not index the text. Thus the speed is the speed at which it can read the files.

**Highlights and saved searches.** Totality highlights the part of each name that agrees. The star button keeps your saved searches (text, scope and sort order) and the last 20 searches. The settings file contains them.

### Hotkey, tray and quick window

When you close the window, Totality continues to run in the tray (Settings > Background). **Ctrl+Alt+Space** opens a small search window on top of your work. You can change this hotkey in the same settings.

| Key | Function |
|---|---|
| Up / Down | Select a result. |
| **Enter** | Open the item. |
| **Ctrl+Enter** | Show the item in Totality. |
| **Shift+Enter** | Show the item in Explorer. |
| **Ctrl+C** | Copy the path of the item. |
| **Alt+Enter** | Show the properties of the item. |
| **Esc** | Close the window. |

The menu of the tray icon has Search, Open Totality, Rescan indexes and Quit. While Totality runs, `Totality.exe --search report ext:pdf` opens the same window. `Totality.exe --background` starts Totality hidden in the tray. "Start with Windows" uses this command for your account. It does not request administrator rights.

### Other programs: query endpoint, CLI, Flow Launcher

While Totality runs, it answers searches on a local named pipe (`\\.\pipe\totality-search-v1`). Only your Windows user can use the pipe. From a console:

    totality-cli search --pipe --limit 20 report ext:pdf        one path per line; exit 0 found, 1 none, 2 Totality not running
    totality-cli search --pipe --json --scope pc --sort size --desc iso

The top of `crates/totality-service/src/api.rs` describes the request format (search, status, open, reveal, show, showitem). `integrations/flow-launcher/` is a Flow Launcher plugin that uses it. Copy the folder to `%APPDATA%\FlowLauncher\Plugins\Totality`, and read its README.

## Safety

* Totality changes metadata in one transaction. First, it writes file data to free blocks. No metadata refers to these blocks until the commit. Thus, if you cancel or an error occurs before the commit, all allocated blocks stay unchanged.
* The commit first writes an undo journal with the old contents of all the blocks that it will change. It flushes the journal to the disk, writes the blocks, and then deletes the journal. When Totality opens a volume and finds a journal, it restores the old contents. An incomplete journal shows that the write did not start.
* Totality reads each file that it copies to the disk and compares its hash with the source. If they do not agree, it reports Failed.
* Before Totality deletes files on an APFS disk, it copies them to `%APPDATA%\Totality\disk-trash\<timestamp>` on the PC.
* Mac disks open as read-only. Before Totality enables write operations, it asks if you have a backup.

## Limits

Search:

- The fast NTFS scan needs administrator rights and an NTFS drive. For other drives, or without these rights, Totality walks the folders.
- A scan at start finds the changes that occurred while Totality was closed. Totality does not use the NTFS journal for this.
- Content search reads the files and has no text index. The maximum number of results is 5000.
- `PORT-NOTES.md` shows the functions that did not run in a test.

Totality does not support these items:

- Files that macOS compressed (decmpfs).
- Extended attributes and resource forks.
- Rename and hard links.
- Deletion of clones or shared extents (Totality refuses it).
- Symbolic links (Totality ignores them).
- More than one volume in a container (it uses only the first).
- Mount as a drive (WinFsp).
- Drag and drop of files from Explorer into the window. Use drag and drop between locations in the window.

Refer to `PORT-NOTES.md` for the full list and the verification status.

## Licenses

Totality has the [MIT license](LICENSE). The two filesystem libraries, `crates/totality-core` and `crates/totality-fs`, have MIT or Apache-2.0. You can select the license.

The dependencies have permissive licenses, mostly MIT or Apache-2.0. Some dependencies of Tauri have MPL-2.0 (`cssparser`, `selectors`, `option-ext` and related crates). `webpki-roots` has CDLA-Permissive-2.0. The fonts in `app/ui/fonts` (Inter, Inter Tight, Unbounded) have the SIL Open Font License. Their license files are in the same folder. The WebView2 runtime belongs to Microsoft. If a future version adds WinFsp: WinFsp has GPLv3 with a FLOSS exception.
