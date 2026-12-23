# Comparing recovery tools on the lab disks

The lab disks in `D:\lab` have a known list of deleted files (`<disk>.deleted.tsv`). `compare.py` scores any tool on them
the same way: a file counts only when its bytes are identical to the original.

## 1. Totality (automatic)
    python tools\lab\compare.py D:\lab --run-totality

## 2. DMDE and Recuva (by hand, about 10 minutes for the suggested disks)
Suggested disks, each chosen for a different situation:

| disk | situation |
|---|---|
| `ntfs-delete`, `fat32-delete`, `exfat-delete` | plain deletes (random file contents) |
| `ntfs-real` | plain deletes of real JPG, PNG, ZIP, PDF, text |
| `ntfs-folder` | a whole folder deleted |
| `ntfs-frag`, `fat32-frag` | big files stored in pieces, then deleted |
| `ntfs-formatreal` | quick format of a disk full of real files |
| `ntfs-overwritten`, `fat32-overwritten`, `exfat-overwritten` | deleted, then the free space was filled |
| `apfs-delete` | deleted folder on APFS (Recuva cannot read APFS) |
| `ntfs-compressed` | every file compressed by NTFS (`compact /c`), some deleted: made with `make-lab.ps1 -Name ntfs-compressed -Fs ntfs -SizeMB 128 -Scenario delete-compressed` (elevated) |

Steps:
1. Make the disks visible, read-only: `.\tools\lab\compare-mount.ps1 -Lab D:\lab -Disks ntfs-delete,fat32-delete,...`
   It prints a drive letter for each. DMDE can also open the `.vhd` file directly (File > Open image).
2. In the tool, scan that disk and recover **everything it lists as deleted** into
   `D:\lab\compare\<tool>\<disk>\` with `<tool>` = `dmde` or `recuva` (for DMDE keep its folder structure; "Recuva: deep scan on").
   Recover to a different disk than the one scanned (the lab disk is read-only anyway).
3. When done: `.\tools\lab\compare-mount.ps1 -Lab D:\lab -Detach`
4. Score all tools: `python tools\lab\compare.py D:\lab`

On `ntfs-compressed` the `extra` column is high (38) and is not junk: `compact /c` rewrote every file, so the freed clusters hold the old uncompressed copies, and the signature
search finds them (all 52 `$Carved` files there are byte-identical to files of the manifest). The scorer counts a file that is not in the deleted list as extra.

Columns: `right` identical bytes; `damaged` the tool wrote a file but the bytes differ; `silent` damaged and the tool gave no
sign of it (for Totality a rating below intact or a warning counts as a sign; the other tools' output carries none);
`missing` not written at all; `extra` files that are not in the list (junk).

## Result of 22 December 2026 (Totality, The Sleuth Kit 4.15.0, PhotoRec 7.2; DMDE and Recuva not run yet)
`python tools\lab\compare.py D:\lab --run-totality --run-external` on the 16 NTFS, FAT32 and exFAT lab disks (APFS excluded: neither
other tool reads it). The full per-disk table is printed by the command. Sleuth Kit is `fls -d` plus `icat`; PhotoRec ran on the
partition, free space only.

| tool | files back with identical bytes | written but wrong bytes | of those, not flagged by the tool | junk extra files |
|---|---|---|---|---|
| Totality (with `--carve`) | 191 of 309 | 50 | 0 | 2 |
| The Sleuth Kit | 131 of 309 | 52 | 52 | 21 |
| PhotoRec | 86 of 309 | 0 | 0 | 12,220 |

(Totality also recovers 24 of 24 on the APFS lab disk. Its 50 wrong files come from the disks where the freed space was refilled
(exFAT 15, FAT32 14, NTFS 18), one FAT32 disk with real files (1) and the fragmented FAT32 files (2); every one carries a rating below
intact or a warning. Sleuth Kit's 52 are the same kind of file, with nothing to say they are wrong.)

Reading it honestly:
- The lab was built together with Totality's tests, so Totality is tuned to these cases. The real test is DMDE and Recuva on the same disks.
- Totality and Sleuth Kit are equal on plain deletes. Totality is ahead on a quick-formatted disk (58 of 58 against 0, from the old file table
  and the signature search) and on fragmented exFAT files (2 of 2 against 0).
- Sleuth Kit gives no sign that a file is wrong except `(realloc)`; Totality flags every wrong file.
- PhotoRec only recognises known file types, so the lab's random-content files are invisible to it, and it loses names and folders. On the
  disks with real JPG, PNG, ZIP, PDF and DOCX it recovered 8 or 9 of 14. Its thousands of extra files are fragments it took for files.

`ntfs-streams` (scenario `streams-and-slack`) is checked by `crates/totality-recover/tests/lab.rs` (`ntfs_streams_and_names_left_in_folder_indexes`), not by `compare.py`: its ground truth includes names with no data to compare, and alternate streams.
