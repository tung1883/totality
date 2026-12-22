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

Steps:
1. Make the disks visible, read-only: `.\tools\lab\compare-mount.ps1 -Lab D:\lab -Disks ntfs-delete,fat32-delete,...`
   It prints a drive letter for each. DMDE can also open the `.vhd` file directly (File > Open image).
2. In the tool, scan that disk and recover **everything it lists as deleted** into
   `D:\lab\compare\<tool>\<disk>\` with `<tool>` = `dmde` or `recuva` (for DMDE keep its folder structure; "Recuva: deep scan on").
   Recover to a different disk than the one scanned (the lab disk is read-only anyway).
3. When done: `.\tools\lab\compare-mount.ps1 -Lab D:\lab -Detach`
4. Score all tools: `python tools\lab\compare.py D:\lab`

Columns: `right` identical bytes; `damaged` the tool wrote a file but the bytes differ; `silent` damaged and the tool gave no
sign of it (for Totality a rating below intact or a warning counts as a sign; the other tools' output carries none);
`missing` not written at all; `extra` files that are not in the list (junk).
