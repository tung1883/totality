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
