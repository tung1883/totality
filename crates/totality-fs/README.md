# totality-fs

FAT12/16/32, exFAT and NTFS behind one trait, on top of any `Read + Write + Seek` stream.

**Back up first.** Writing to a filesystem can lose data.

## Per filesystem

| | Read | Write | Basis |
|---|---|---|---|
| FAT | yes | yes | the `fatfs` crate |
| exFAT | yes | yes | written from Microsoft's published specification |
| NTFS | yes | yes, with limits | written from the published on-disk format; `$LogFile` is not written, so an interrupted change makes Windows run `chkdsk` |

NTFS refuses to change compressed, encrypted, linked and very fragmented files, and opens volumes that were not shut down cleanly read-only.

## How it is checked

- Damaged exFAT, FAT and NTFS volumes are thrown at every operation (`cargo test -p totality-fs`).
- NTFS writing is checked against Windows: `tests/ntfs_vhd.rs` with `tools/ntfs-vhd-check.ps1` (needs an elevated shell).

## Third-party data

`src/upcase.bin` is the compressed up-case table that the exFAT specification publishes (5836 bytes, table checksum `0xE619D30D`).

## License

MIT or Apache-2.0, at your choice.
