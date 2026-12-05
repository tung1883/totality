<p align="center">
  <img src="docs/images/logo.svg" width="96" alt="Totality logo: three circles in one line">
</p>

<h1 align="center">Totality</h1>

<p align="center"><b>All your files in one fast window: PC drives, Mac disks and clouds.</b></p>

![Totality showing the photos on a Mac disk as thumbnails](docs/images/photos.png)

> [!CAUTION]
> Totality is a beta. **Make a backup of a disk before you write to it.** A write can cause loss of data.

## Why Totality

| | |
|---|---|
| **Fast, and light for what it holds** | Written in Rust. Finds names among millions of files as you type. |
| **Your clouds beside your drives** | MEGA, Google Drive, Dropbox, Box, Proton Drive, Backblaze B2 and more, through [rclone](https://rclone.org). Browse, copy and synchronize. |
| **Free places to store files** | Encrypted files on Telegram, Discord, GitHub and Archive.org, or files saved as PNG pictures in a folder that already syncs, such as iCloud Drive. |
| **Mac disks on Windows** | Reads and writes APFS disks. No virtual machine and no driver. |

Also: FAT, exFAT and NTFS, and VeraCrypt vaults.

## Speed and memory

Measured on one Windows 10 computer with about 2.5 million files:

| | |
|---|---|
| First scan of the system drive, as administrator (NTFS fast scan) | about 9 s |
| First scan without administrator rights | 25 to 45 s |
| Search through 1 million names (benchmark, median) | about 20 ms |
| Memory of the Totality process, with 2.4 million files indexed | about 220 MB |

The window uses WebView2, and the cloud functions use rclone. Their memory comes on top.

## Search

Press **Ctrl+Alt+Space** in any program, type a part of a name, and press Enter.

![A search for "report" that finds two files in different folders](docs/images/search.png)

You can filter by type, size, date, folder and text in the files. The `?` button shows all the terms:

![The list of search terms](docs/images/syntax.png)

Full description: [docs/search.md](docs/search.md).

## Clouds and free storage

Add a cloud in **Settings > Cloud**. Totality can download rclone for you. Each cloud then shows beside your drives.

- **Swarm (Telegram, Discord, GitHub, Archive.org):** Totality encrypts your files and stores them in pieces through bots, repositories and keys of your own. Each service you set up gets a copy. Several bots work faster. An upload that stopped continues when you copy the file again.
  - The list of your files is on this PC and also, encrypted, on the services (pinned in your chat or channel). On a new PC, add the same accounts and passphrase, then use **Get file list from the services**.
  - **Check and repair copies** finds pieces a service lost and makes them again from another copy.
  - You can import the files you stored with fileswarm.
  - Keep your passphrase: nobody can read the files without it.
- **PNG stores:** Totality saves your files as PNG pictures in a folder that you select. Your cloud program synchronizes that folder.
- **iCloud Photos** without Apple's program is planned. It does not work yet.

Free services have their own rules and limits. They can remove files or close an account. **Do not keep the only copy of a file there.**

## Install

1. Download `Totality.zip` from the [releases](https://github.com/tung1883/totality/releases) and extract it.
2. Run `Totality.exe`. It needs the WebView2 runtime, which current Windows 10 and 11 versions include with Edge.
3. To read or write a physical disk, start Totality as administrator (Settings > About > Restart as Administrator).

The programs are not signed. Windows SmartScreen can show a warning.

## How it protects your Mac disks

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

## Libraries

The filesystem code is in separate libraries that you can use in your own program:

| Library | Function |
|---|---|
| [`totality-core`](crates/totality-core) | APFS |
| [`totality-fs`](crates/totality-fs) | FAT, exFAT and NTFS |

## For developers

[docs/development.md](docs/development.md) describes the layout, the build, the tests and the command line tool.

## License

Totality and its libraries have the [MIT license](LICENSE).
