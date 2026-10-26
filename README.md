# Block (Rust)

A Windows app that reads and writes Mac-formatted (APFS) disks by itself: no VM, no driver. Browse, copy,
delete and sync between PC folders and APFS disks with a drag-and-drop UI. WinFsp (a drive letter) is optional
and not built into this version yet.

Scope: unencrypted, snapshot-free, single-checkpoint APFS volumes. Anything else (encrypted, sealed,
snapshotted, Fusion, very large containers) is detected and refused with a plain message; nothing is written.

## Layout

| Path | What |
|---|---|
| `crates/apfs-core` | On-disk format: checksums, name hash, B-trees, space manager, volume, filesystem, undo journal, `Session` (progress, cancel, verify) |
| `crates/apfs-sync` | Two-way sync planner + executor (state file is JSON, compatible with the Python tool) |
| `crates/apfs-win` | Windows only: disk enumeration, partition info, volume lock/dismount, raw I/O, elevation, device-change events, WinFsp detection. No shell is ever spawned |
| `crates/apfs-service` | Framework-independent app logic (locations, transfers, delete/trash, sync, settings) |
| `crates/apfs-cli` | `disks`, `inspect`, `ls`, `get`, `put`, `rm` |
| `app/src-tauri`, `app/ui` | Tauri 2 shell + the HTML/JS UI (design from `../apfs-reader/mockup/gui-mockup.html`) |
| `tools/diff_py.py` | Differential test against the Python reference (byte-identical images) |
| `../apfs-reader/legacy-python` | The Python reference implementation; kept runnable |

## Build

This machine has no MSVC linker, so everything uses the GNU toolchain:

```powershell
. .\env.ps1                    # GNU toolchain + MinGW on PATH for this shell only
cargo build --release          # CLI and libraries
.\build-app.ps1 -Release       # the Tauri app (links with rustup's lld: GNU ld 2.40 crashes on the resources)
cargo test --release           # needs disk images, see below
```

The app needs `WebView2Loader.dll` next to `Block.exe` (the build puts it in `target/release`) and the
WebView2 runtime (present on current Windows 10/11 with Edge).

## Tests

Image-based tests read `*.img` files from `APFS_TEST_DIR` (default `D:\VM`) and skip when it is missing. They only
ever write to temp copies. Generate images with `legacy-python/dev_oracle.py mk` (needs the dev VM).

* `cargo test --release` : unit, node round-trip on every image, crash/recovery at every commit write, session
  (verify, cancel), sync (ported planner tests + end-to-end), service (all transfer directions), edge cases, fuzz.
* `python tools/diff_py.py D:/VM/d_default.img` : Python and Rust produce byte-identical images for the same puts/removes.

## CLI

```
apfs-cli disks
apfs-cli inspect --image X.img            (or --disk N [--partition P], elevated shell)
apfs-cli ls  --image X.img /folder
apfs-cli get --image X.img /folder/file local-copy
apfs-cli put --image X.img local-folder /dest        (writes the image)
apfs-cli rm  --image X.img /folder/file              (writes the image)
apfs-cli search --image X.img report ext:pdf         (indexes the volume, prints matches)
```

Writing to a physical disk (`--disk`) additionally requires `--i-have-a-backup`.

## Search from anywhere

Block keeps running in the tray when you close its window (switch in Appearance > Background). **Ctrl+Alt+Space**
(changeable there) opens a small search window over whatever you are doing: type, Up/Down to choose, **Enter** opens
the item, **Ctrl+Enter** shows it in Block, **Shift+Enter** shows it in Explorer, **Ctrl+C** copies its path,
**Alt+Enter** shows its properties, **Esc** closes. The same window opens from the command line while Block runs:
`Block.exe --search report ext:pdf`. `Block.exe --background` starts hidden in the tray, which is what "Start with
Windows" (same panel) sets up for your account; it never asks for administrator rights, so the NTFS fast scan stays a
manual "Restart as Administrator".

## Other programs: query endpoint, CLI, Flow Launcher

While Block runs it answers searches on a local named pipe (`\\.\pipe\block-search-v1`, your Windows user only). From a console:

    apfs-cli search --pipe --limit 20 report ext:pdf        one path per line; exit 0 found, 1 none, 2 Block not running
    apfs-cli search --pipe --json --scope pc --sort size --desc iso

The request format (search, status, open, reveal, show, showitem) is documented at the top of
`crates/apfs-service/src/api.rs`. `integrations/flow-launcher/` is a Flow Launcher plugin built on it (copy the folder to
`%APPDATA%\FlowLauncher\Plugins\Block`; see its README).

## Search PC drives

Block indexes the file names of your fixed PC drives at start (no admin needed) and of every connected Mac disk. The
search box scope button cycles `This folder`, `This disk`, `PC drives`, `Everywhere`. The saved index of a drive is
searchable immediately while it rescans in the background. The Appearance panel (palette button) lists the drives to
index, a Rescan button each, folders to skip and a hidden/system-files switch. Click a column header of the results
to sort by name, folder, date or size (click again to reverse, a third time for relevance); the list shows up to 5000
results and says how many matched in all. While Block runs, new, renamed, changed and deleted files show up in the
results within about a second; changes made while it was closed are found by the rescan at start.

## Safety model

* Metadata is edited in place inside one transaction. File data goes to free blocks first; they stay unreferenced
  until the commit, so cancelling or failing before it leaves every allocated block untouched.
* The commit first writes an undo journal (old contents of every block it will touch, fsynced), then the blocks, then
  deletes the journal. On open, a leftover journal is rolled back; a truncated one means the write never started.
* Every pushed file is read back from the disk and hashed against its source; a mismatch is reported as Failed.
* Deleting on an APFS disk first copies the files to `%APPDATA%\apfs-reader\disk-trash\<timestamp>` on the PC.
* Mac disks open read-only; enabling read/write asks whether you have a backup.

## Known limits

Not supported yet: files compressed by macOS (decmpfs), extended attributes/resource forks, rename, hard links,
clones/shared extents on delete (refused), symlinks (skipped), more than one volume per container (first only),
Mount as drive (WinFsp), dropping files from Explorer onto the window (the webview's drag-and-drop between locations
inside the window is used instead). See `PORT-NOTES.md` for the full list and verification status.

## Licences

Application code: yours to choose. Dependencies are MIT/Apache-2.0 (Tauri, windows-sys, sha2, serde, caseless,
unicode-normalization). The WebView2 runtime is Microsoft's. If WinFsp mounting is added later: WinFsp is GPLv3
with a FLOSS exception; distributing a closed-source product that uses it needs WinFsp's commercial licence.
