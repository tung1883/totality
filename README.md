# Totality (Rust)

A Windows app that reads and writes Mac-formatted (APFS) disks by itself: no VM, no driver. Browse, copy,
delete and sync between PC folders and APFS disks with a drag-and-drop UI. WinFsp (a drive letter) is optional
and not built into this version yet.

It is also a fast file-name search over **every PC drive and every connected Mac disk**: an always-current index, a
global hotkey that opens a small search window from any program, and a local query endpoint (command line and a
Flow Launcher plugin). See "Search everything" below.

Scope: unencrypted, snapshot-free, single-checkpoint APFS volumes. Anything else (encrypted, sealed,
snapshotted, Fusion, very large containers) is detected and refused with a plain message; nothing is written.

## Layout

| Path | What |
|---|---|
| `crates/totality-core` | On-disk format: checksums, name hash, B-trees, space manager, volume, filesystem, undo journal |
| `crates/totality-transfer` | Copies to and from a volume with progress, cancel and verification (`Session`), trash, ignore rules, reading while a copy runs |
| `crates/totality-index` | The file-name index and query engine (flat arrays, substring scan, sorting, live updates) |
| `crates/totality-sync` | Two-way sync planner + executor (state file is JSON, compatible with the Python tool) |
| `crates/totality-win` | Windows only: disk enumeration, partition info, volume lock/dismount, raw I/O, elevation, device-change events, WinFsp detection, the PC drive walk and change watcher, the named pipe, autostart. No shell is ever spawned |
| `crates/totality-service` | Framework-independent app logic (locations, transfers, delete/trash, sync, settings, search indexes, the query endpoint API) |
| `crates/totality-cli` | `disks`, `inspect`, `ls`, `get`, `put`, `rm`, `search` (also `search --pipe` against a running Totality) |
| `app/src-tauri`, `app/ui` | Tauri 2 shell + the HTML/JS UI |
| `integrations/flow-launcher` | Flow Launcher plugin (Python, standard library only) |
| `tools/package.ps1` | Builds the portable bundle `dist\Totality` and `dist\Totality.zip` |
| `tools/diff_py.py` | Differential test against the earlier Python implementation (byte-identical images); that code is not part of this repository |

## Build

This machine has no MSVC linker, so everything uses the GNU toolchain:

```powershell
. .\env.ps1                    # GNU toolchain + MinGW on PATH for this shell only
cargo build --release          # CLI and libraries
.\build-app.ps1 -Release       # the Tauri app (links with rustup's lld: GNU ld 2.40 crashes on the resources)
cargo test --release           # needs disk images, see below
```

The app needs `WebView2Loader.dll` next to `Totality.exe` (the build puts it in `target/release`) and the
WebView2 runtime (present on current Windows 10/11 with Edge). `.\tools\package.ps1` builds both programs and
collects `Totality.exe`, `WebView2Loader.dll`, `totality-cli.exe`, `integrations\` and this README into `dist\Totality` and
`dist\Totality.zip` (close Totality first: "file in use").

## Tests

Image-based tests read `*.img` files from `APFS_TEST_DIR` (default `D:\VM`) and **fail** when they are missing
(`APFS_SKIP_IMAGES=1` skips them). They only ever write to temp copies. On Linux, `tools/make-test-images.sh` makes the
images (needs `apfsprogs`); with `APFS_KEEP_DIR` set, the written images are kept for `tools/check-images.sh`,
which runs `apfsck` on them.

* `cargo test --release` : unit, node round-trip on every image, crash/recovery at every commit write, session
  (verify, cancel), sync (ported planner tests + end-to-end), service (all transfer directions), edge cases, fuzz.
* `python tools/diff_py.py D:/VM/d_default.img` : Python and Rust produce byte-identical images for the same puts/removes.
* `cargo test --release --workspace --exclude totality-app` : the whole workspace without the app (GNU `ld` cannot link
  the app's test binary). Search tests need no images: walking and watching temp folders, the query endpoint on a real
  test pipe, live updates, diagnostics.
* `python integrations/flow-launcher/test_main.py` : the plugin (a live test runs only while Totality is running).
* Performance guards, slow, so `#[ignore]`d (run them after touching the index or the walk):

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

Writing to a physical disk (`--disk`) additionally requires `--i-have-a-backup`.

## Search everything

Totality indexes the file names of your fixed PC drives at start (**no administrator rights needed**; USB drives can be
switched on in Settings) and of every connected Mac disk, and keeps the index current while it runs.

* **Scope.** The scope button next to the search box cycles `This folder`, `This disk`, `PC drives`, `Everywhere`
  (Settings > General sets where it starts and how many results to show, up to 5000; the status line says how many
  matched in all). The saved index of a drive is searchable at once while it rescans in the background.
* **Results.** Click a column header to sort by name, folder, date or size (again to reverse, a third time for relevance).
  The list is virtual: thousands of rows scroll smoothly.
* **Always current.** New, renamed, changed and deleted files show up within about a second (a change watcher per
  drive). Changes made while Totality was closed are found by the rescan at start. A walked drive takes about 25-45 s for
  2.4 million files. Started as administrator (Settings > About > Restart as Administrator), Totality reads NTFS drives
  from the file table instead: the same 2.4 million files in about 9 s. You can turn this off in Settings > Search index.
* **Settings** (gear button): General (search defaults, Quick access), Search index (drives, rescan, folders to skip,
  hidden/system files), Background (hotkey, tray, start with Windows), Appearance, About (versions, memory, one line per
  index, *Copy diagnostics* for a bug report, *Restart as Administrator*, the data folder).

### Search syntax

The `?` button next to the search box shows this table. Terms combine with AND.

| Write | Matches |
|---|---|
| `report invoice` | names containing both words, any order, any case; accents are ignored (`cafe` finds `Café`) |
| `"annual report"` | the exact phrase (a quoted token is always text, never a keyword) |
| `img_*.jpg`, `no?es` | `*` any run of characters, `?` one character; the whole name must fit |
| `ext:pdf`, `ext:jpg,png` | extension (several with commas) |
| `size:>10mb`, `size:1mb..4gb`, `size:=0` | size (`b kb mb gb tb`); a folder's size is everything below it |
| `date:2026-05-05`, `date:2026-05`, `date:>2026-01-01`, `date:2025-03..2025-06` | modification date: a day, month or year; ranges include both ends (`dm:` is the same) |
| `len:>40`, `len:5..10` | length of the name in characters |
| `folder:` / `file:` | only folders / only files (`folder:docs` also needs `docs` in the name) |
| `attrib:h`, `attrib:hs`, `attrib:!r` | hidden, system, read-only, `d` folder; every letter must hold, `!` or `-` negates the next letter |
| `parent:docs/work`, `infolder:docs` | items directly in that folder / anywhere below it (a drive such as `C:\Users\me` limits the search to that drive) |
| `regex:^img_\d+`, `regex:"a b"` | a regular expression on the name (quote it if it has spaces); case-insensitive unless `case:` is on; a bad one shows its error |
| `path:docs`, `docs/work`, `docs\work` | match the whole path; a term with a `/` or `\` in it is a path match automatically |
| `case:Foo`, `ww:test`, `diacritics:café` | case-sensitive, whole word (letters, digits and `_` are word characters), accents must match |
| `nocase:`, `noww:`, `noregex:`, `nopath:`, `nodiacritics:` | turn a modifier off again |
| `content:"some text"` | text inside the files, see below |

A modifier written on its own (`case: report .txt`) applies to every term after it; in front of a term (`case:Report`) it
applies to that term only.

**Looking inside files.** `content:text` (or the *In files* button, which turns the plain words of your search into the
text to look for) opens the files the rest of the search leaves and reports the ones that contain the text,
case-insensitively, while it reads: the status line shows the progress and matches appear as they are found. It
understands UTF-8 and UTF-16 (with a BOM), skips files that look binary, and reads at most the first 64 MB of a file.
Name the files with a word, `ext:`, `parent:`, `size:` or `date:` first: without any such condition it refuses to start
on more than 5,000 files, with one on more than 100,000. A new search cancels the running one. The text itself is not
indexed, so this is as fast as reading the files is.

**Highlights, saved searches.** The matched part of each name is highlighted. The star button keeps saved searches (text,
scope and sort) and the last 20 searches; both are stored in the settings file.

### From anywhere: hotkey, tray, quick window

Totality keeps running in the tray when you close its window (Settings > Background). **Ctrl+Alt+Space** (changeable
there) opens a small search window over whatever you are doing: type, Up/Down to choose, **Enter** opens the item,
**Ctrl+Enter** shows it in Totality, **Shift+Enter** shows it in Explorer, **Ctrl+C** copies its path, **Alt+Enter** shows its
properties, **Esc** closes. The tray icon's menu has Search, Open Totality, Rescan indexes and Quit. The same window opens
from the command line while Totality runs: `Totality.exe --search report ext:pdf`. `Totality.exe --background` starts hidden in the
tray, which is what "Start with Windows" sets up for your account; it never asks for administrator rights.

### Other programs: query endpoint, CLI, Flow Launcher

While Totality runs it answers searches on a local named pipe (`\\.\pipe\totality-search-v1`, your Windows user only). From a console:

    totality-cli search --pipe --limit 20 report ext:pdf        one path per line; exit 0 found, 1 none, 2 Totality not running
    totality-cli search --pipe --json --scope pc --sort size --desc iso

The request format (search, status, open, reveal, show, showitem) is documented at the top of
`crates/totality-service/src/api.rs`. `integrations/flow-launcher/` is a Flow Launcher plugin built on it (copy the folder to
`%APPDATA%\FlowLauncher\Plugins\Totality`; see its README).

## Safety model

* Metadata is edited in place inside one transaction. File data goes to free blocks first; they stay unreferenced
  until the commit, so cancelling or failing before it leaves every allocated block untouched.
* The commit first writes an undo journal (old contents of every block it will touch, fsynced), then the blocks, then
  deletes the journal. On open, a leftover journal is rolled back; a truncated one means the write never started.
* Every pushed file is read back from the disk and hashed against its source; a mismatch is reported as Failed.
* Deleting on an APFS disk first copies the files to `%APPDATA%\Totality\disk-trash\<timestamp>` on the PC.
* Mac disks open read-only; enabling read/write asks whether you have a backup.

## Known limits

Search: the NTFS fast scan needs administrator rights and an NTFS drive (other drives, and Totality without admin rights, walk the folders); changes made while Totality is closed are found by a rescan at start, not from the NTFS journal; content search reads files (no text index), results capped at 5000. `PORT-NOTES.md` lists what was never run.

Not supported yet: files compressed by macOS (decmpfs), extended attributes/resource forks, rename, hard links,
clones/shared extents on delete (refused), symlinks (skipped), more than one volume per container (first only),
Mount as drive (WinFsp), dropping files from Explorer onto the window (the webview's drag-and-drop between locations
inside the window is used instead). See `PORT-NOTES.md` for the full list and verification status.

## Licences

Totality is under the [MIT license](LICENSE). The two filesystem libraries, `crates/totality-core` and
`crates/totality-fs`, are under MIT or Apache-2.0, at your choice.

Dependencies are under permissive licences, mostly MIT or Apache-2.0; a few that come with Tauri are MPL-2.0
(`cssparser`, `selectors`, `option-ext` and relatives) and `webpki-roots` is CDLA-Permissive-2.0. The fonts in
`app/ui/fonts` (Inter, Inter Tight, Unbounded) have their own licence, the SIL Open Font License. The WebView2
runtime is Microsoft's. If WinFsp mounting is added later: WinFsp is GPLv3 with a FLOSS exception.
