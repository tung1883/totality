# Search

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
