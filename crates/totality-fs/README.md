# totality-fs

A library for FAT12, FAT16, FAT32, exFAT and NTFS, with one trait. It operates on any stream that is `Read + Write + Seek`.

CAUTION: Make a backup before you write to a volume. A write can cause loss of data.

## Filesystems

| Filesystem | Read | Write | Source of the code |
|---|---|---|---|
| FAT | yes | yes | The `fatfs` crate. |
| exFAT | yes | yes | New code, from the specification that Microsoft publishes. |
| NTFS | yes | yes, with limits | New code, from the published disk format. The library does not write `$LogFile`. Thus, after an interruption, Windows runs `chkdsk`. |

For NTFS, the library does not change files that are compressed, encrypted, linked or very fragmented. If the last shutdown of a volume was not correct, the library opens it only for read operations.

## Tests

- Tests give damaged exFAT, FAT and NTFS volumes to all operations: `cargo test -p totality-fs`.
- Windows does a check of the NTFS write functions: `tests/ntfs_vhd.rs` with `tools/ntfs-vhd-check.ps1`. This test needs a shell with administrator rights.

## Data from other sources

`src/upcase.bin` is the compressed up-case table that the exFAT specification publishes (5836 bytes, table checksum `0xE619D30D`).

## License

MIT or Apache-2.0. You can select the license.
