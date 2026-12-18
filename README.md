<h1>
<p align="center">
  <img src="docs/images/logo.svg" alt="Totality logo" width="128">
  <br>Totality
</h1>
  <p align="center">
    A fast file manager for Windows that reads and writes Mac disks.
    <br />
    PC drives, Mac disks and clouds in one window, with search as you type.
    <br />
    <a href="#about">About</a>
    ·
    <a href="#download">Download</a>
    ·
    <a href="#documentation">Documentation</a>
    ·
    <a href="CONTRIBUTING.md">Contributing</a>
    ·
    <a href="HACKING.md">Developing</a>
  </p>
</p>

![Totality showing the photos on a Mac disk as thumbnails](docs/images/photos.png)

## About

Plug a Mac disk into a Windows PC and Windows offers to format it. Totality
opens it. It reads and writes APFS without a virtual machine and without a
driver, finds any file name on your drives as you type, and puts your clouds
beside them.

**`totality-core`** (APFS) and **`totality-fs`** (FAT, exFAT, NTFS) are the
filesystem libraries, usable in your own programs:
[`crates/totality-core`](crates/totality-core),
[`crates/totality-fs`](crates/totality-fs).

> [!CAUTION]
> Totality is a beta that writes to disks. **Back up a disk before you write to it.**

## Download

Get `Totality.zip` from the [releases](https://github.com/tung1883/totality/releases),
extract it and run `Totality.exe`. The programs are not signed, so Windows
SmartScreen can warn you. Physical disks need Totality to run as administrator.

## Documentation

- [Search](docs/search.md): the hotkey, the search terms and the command line.
- [Development](docs/development.md): layout, tests and the command line tool.

## Contributing and Developing

Reports of disks that Totality refuses or gets wrong are the most useful thing
you can send. Read [Contributing to Totality](CONTRIBUTING.md) first, and
[Developing Totality](HACKING.md) to build it.

## Roadmap and Status

Totality is in beta. It is used by its author and has not yet been used widely.

The plan, roughly in order:

|  #  | Step | Status |
| :-: | --- | :----: |
| 1 | Reading and writing APFS with an undo journal | ✅ |
| 2 | Search over millions of file names | ✅ |
| 3 | FAT, exFAT and NTFS | ✅ |
| 4 | Clouds through rclone | ⚠️ |
| 5 | Encrypted storage on Telegram, Discord, GitHub and Archive.org | ⚠️ |
| 6 | Writes to real Mac disks checked by macOS | ❌ |
| 7 | Renaming on Mac disks | ❌ |
| 8 | Files that macOS compressed | ❌ |
| 9 | Encrypted and snapshotted APFS volumes | ❌ |
| 10 | A drive letter for Mac disks | ❌ |
| 11 | A signed installer | ❌ |
| 12 | The libraries on crates.io | ❌ |
| 13 | iCloud Photos without Apple's program | ❌ |

#### Reading and writing APFS

Writes go through an undo journal, so an interrupted change is rolled back. The
tests cut the power at every write of a commit, damage metadata on purpose and
let `apfsck` examine the results.

#### Search

On one Windows 10 PC with about 2.5 million files, the first scan takes about
9 seconds as administrator (25 to 45 without), and the process holds the index
in about 220 MB. The window and rclone use memory on top.

![A search for "report" that finds two files in different folders](docs/images/search.png)

#### Clouds and storage

These pass their tests against stand-ins but have had little use on real
accounts. Free services have their own rules and can remove files or close
accounts. Do not keep your only copy there.

#### Checked by macOS

One write test on a real APFS stick passed Totality's own checker. First Aid on
a Mac has not examined it yet.

## How it protects your data

- A change is one transaction: new data goes to free blocks first.
- The old contents of every block to be changed are written to a journal and flushed.
- Every copied file is read back and compared with its source.
- Deleted files on Mac disks are copied to the PC first.
- Mac disks open as read-only until you allow writing.

## Related projects

Other projects by the same author:

- [Umbr](https://github.com/tung1883/umbr): Run many AI coding agents without losing grip on your system.
- [faultdisk](https://github.com/tung1883/faultdisk): Inject a faulty mock disk to test your program.
- [alloc-guard](https://github.com/tung1883/alloc-guard): Guard yourself against bad allocations.

## License

[MIT](LICENSE)
