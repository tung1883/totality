# Totality for Flow Launcher

Type `b report` in Flow Launcher and get matches from **Totality's index**: every file on your fixed PC drives and the Mac
disks Totality has open, kept current as files change. Totality must be running (it lives in the tray; "Start with Windows"
in its Appearance panel keeps it there).

* **Enter**: open the file (or folder) with its default program.
* **Shift+Enter / context menu**: *Show in Explorer*, *Copy path*, *Show in Totality* (opens Totality's window at the item).
* Totality's syntax works in the query: `b ext:pdf invoice`, `b "annual report" size:>1mb`, `b date:>2026-01-01 folder:`.

## Install

1. Copy this folder to `%APPDATA%\FlowLauncher\Plugins\Totality` (so that `plugin.json` is directly inside it).
2. Restart Flow Launcher (or run *Flow Launcher: Reload Plugin Data*).
3. Python 3 must be installed and be the Python Flow Launcher is set to use (Settings > General > Python path). The plugin
   uses only the standard library.

## How it works

The plugin talks to Totality through a local named pipe, `\\.\pipe\totality-search-v1`, that only your own Windows user can open.
One JSON line goes in, one comes back; nothing is logged, nothing is written to disk, and only paths that are in Totality's
index can be opened. The protocol is described at the top of `crates/totality-service/src/api.rs`. From a console:

    totality-cli search --pipe --limit 20 report ext:pdf         (prints one path per line; exit 0 found, 1 none, 2 Totality not running)
    totality-cli search --pipe --json --scope pc --sort size --desc iso

## Tests

    python test_main.py

Mapping tests run without Totality; the live test (a real search through the pipe, must answer in < 100 ms) runs only when
Totality is running. **Not tested against a real Flow Launcher**: the JSON-RPC shapes follow Flow Launcher's Python plugin
documentation (`method` / `parameters` in, `result` / `JsonRPCAction` / `ContextData` out) and were exercised with
`test_main.py`'s harness, nothing more.
