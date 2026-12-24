# Totality's recovery against DMDE and Recuva, from their code and documentation

Sources: DMDE 4.4.4: its manual (`D:\re-work\chm`) and the decompile map (`D:\re-work\out`). Recuva: the source paths, class names and
strings in `recuva64.exe` (there is no manual to read). Neither program was run. "Totality" is the code in `crates/totality-recover`.
A feature listed for DMDE comes from its manual; where the decompile confirmed it, that is said. This is a comparison of what the
programs can do, not of how well: the lab (`tools/lab/COMPARE.md`) is where results are compared, and DMDE and Recuva have not been run on it.

## File systems and containers

| | DMDE | Recuva | Totality |
|---|---|---|---|
| NTFS | yes, with compression and encryption | yes | yes, **compressed files too** (LZNT1, checked against Windows' own compressor); encrypted ones are reported, not read |
| FAT12/16/32, exFAT | yes | FAT and exFAT | yes |
| ext2/3/4 | yes | one `ext4` string, no engine found | yes (journal copies of inodes included) |
| HFS+/HFSX, APFS, btrfs | yes | no | yes (btrfs: one device) |
| ReFS | yes | no | **no, and not planned**: the format is not published |
| UDF (optical discs) | no | **yes** (`LibRecuva\Udf\*`, with its virtual allocation table) | **yes, on an ordinary physical partition** (UDF 1.02 to 2.60 as Windows writes it; deleted entries, entries no folder lists); **not** the virtual partition of write-once and rewritable media, the sparing partition or the metadata partition: those are refused with a message |
| RAID | 0, 1, 4, 5, 6, delayed parity, custom striping, JBOD, automatic detection | no | 0, 1, 4, 5 and 6 (md's four parity layouts for 5 and 6), JBOD, delayed parity, data offset, one disk lost in 4/5 and two in 6, read errors rebuilt from parity, automatic detection (stripe, layout, order, offset). **No arbitrary custom striping, no nested RAID.** |
| Disk images | raw, E01 (Pro) | creates VHD | reads raw images and VHD as flat files; no E01 |

## Finding deleted files

| | DMDE | Recuva | Totality |
|---|---|---|---|
| Quick listing of deleted entries | yes | yes | yes |
| Whole-disk scan, jumping order, resumable log | yes (confirmed in the decompile) | "deep scan" | yes: jumping order, checkpoint for NTFS and APFS, the next piece read ahead while the last is parsed |
| Several "volume versions" with quality columns | yes | no | **volumes found on a disk are ranked by a quality measure** (`recover volumes`, `--volume N`); **APFS: the earlier states of a volume** (`recover versions`, `--version N`: files deleted since are live again as far as their tree nodes survive). Other file systems keep one state. |
| NTFS `BAAD` records, `INDX` blocks | yes (confirmed) | no | yes, **including names left in the slack of index blocks** (checked on a real volume: 143 of 150 names whose records were gone) |
| NTFS `$LogFile` | yes (option) | no | **images of file records and index pages found inside it** (not read as a log: no replay) |
| NTFS shifted MFT records, extra found, technical records | yes (options) | no | partly (the whole-volume search finds shifted records); no option set |
| FAT: choice of FAT1, FAT2 or neither, check against bad sectors | yes | `FatTableImpl` | **yes**: both copies read around damage, the better one followed (`--fat 1\|2\|auto`) |
| FAT: folders found by their cluster contents | yes | yes (`FolderClusterVerifier`) | yes |
| Lost folders grouped under a placeholder | `$Root`, `$Raw`, `$Lost` style | folders rebuilt (`FolderReconstructor`) | yes: `$Orphan/dir-N`, `$Lost/dir-N` |
| Overwritten data detected | partly (cluster map) | state (excellent … unrecoverable) | yes: five ratings from the allocation bitmap |
| Content check of the recovered file | no | PNG reader (`RImagePNG`) | yes: JPEG, PNG, GIF, PDF, ZIP/Office, text, BMP, RIFF, MP4, SQLite, OGG, EXE |
| Damaged boot sector | boot sector copy used | n/a | yes: NTFS, FAT32 and exFAT fall back to their copy |

## Signature search ("raw")

| | DMDE | Recuva | Totality |
|---|---|---|---|
| Built-in types | many, in `rawsign.ini` | the wizard's categories | 13 families with exact length rules |
| Wildcard byte and bit masks in a signature | yes (`?`, `\mXY`) | no | **yes** (`??`, `VV&MM`) |
| Signature at a variable offset | yes | no | **yes** (`at=MIN..MAX`, within the first 4096 bytes) |
| End-of-file signature, fixed size | yes | no | yes |
| Several signatures combined | partly | no | yes (AND, AND NOT, OR) |
| Size from the next found signature | yes | no | **yes** (`until=next`, with the four-fixed-bytes "reliable" rule and `container=yes`) |
| Signature made from sample files, with a test | yes | no | **yes** (`recover make-type`, `recover test-type`) |
| Fragments of some types joined | yes | no | **no** |
| Free space only (`$Raw` filter) | yes | yes | yes |
| A hit costs about the size of the file, not the free space behind it | n/a | n/a | yes (window of 1 MiB, grown fourfold when needed) |
| Mail: mbox files | no | **yes** (`MboxFileRecordImpl`) | **no** |

## Recovering, imaging, tools

| | DMDE | Recuva | Totality |
|---|---|---|---|
| Destination on the same disk as the source | warns | warns | **refuses** (`safety.rs`) |
| Sector list of a file's fragments | yes (also HTML lists) | no | **yes** (`recover sectors`: sectors or bytes, text or CSV, only inside given ranges, only files touching the unreadable stretches of an image's `.bad.txt`); no HTML |
| NTFS alternate data streams | Pro | no | **yes** (`--streams`, listed as `file:stream`; off by default because most downloads carry a tiny `Zone.Identifier`) |
| Partition table search and restore | yes | no | searches (GPT, boot sectors, ext/HFS+/btrfs by structure); never writes, by design |
| Imaging a failing disk | log, resume, several passes, reverse copy | image to VHD | log, resume, narrowed bad sectors, `--passes N`, `--reverse` (a solid bad zone is skipped in the first pass and retried sector by sector later) |
| Disk editor with templates, cluster map | yes | no | text hex view and usage map only |
| Secure delete (wipe) | fill sectors | yes | not in scope |
| iPod drives | no | yes | not in scope |

## Where each feature can be used

The library does everything above, and `totality-cli recover ...` has an option or a command for each feature. The app's Recover screen has three
panes: sources (drives, images, RAID sets, with the volumes found on each and how healthy each looks), results (a table with a tag and count for each
group, a legend, a strip of the disk), and an inspector for the chosen file. It reaches: the volume to read, an earlier state of an APFS volume, the FAT
table, a RAID set (with detection of its settings), own file types (made from sample files, tested on a file), alternate data streams, the sector list of
a file, a hex view of where it begins on the disk, a picture of it and a check of a copy of it, imaging a failing disk (passes, from the end), and saving
and opening a scan. Only the command line has: the usage map as text (`recover map`) and the free-form hex dump of any place on a disk (`recover hex`).

## Where this leaves Totality

Ahead: ratings that never claim more than was checked, a content check on every recovered file, no writes to the source (and a refusal
to write to the same disk), btrfs/ext/HFS+/APFS older-copy recovery, bad sectors narrowed to the sector, RAID read errors rebuilt from parity.

Still behind: ReFS, UDF on rewritable media (above), mbox, joining fragments in the signature search,
the disk editor, E01 images, arbitrary custom RAID striping.

What was verified on real (Windows- or macOS-made) volumes and what only on synthetic ones is listed in `docs/development.md` (Tests).
