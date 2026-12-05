# totality-core

A library that reads and writes APFS volumes without macOS. The volumes must not be encrypted and must not have snapshots. Totality uses this library for APFS.

CAUTION: Make a backup before you write to a volume. A write can cause loss of data. Tests of this library used only a small number of volumes.

## Functions

- It lists, reads, makes, renames, moves and deletes files and folders.
- It writes through an undo journal. If an interruption stops a commit, the library reverses the commit when you next open the volume for write operations. The journal contains checksums and the identity of its volume.
- `check()` examines the trees and the counters.

## What the library refuses

- Volumes that are encrypted or sealed, or that have snapshots.
- Fusion volumes.
- Very large containers with chunk-info address blocks.
- Deletion of files that have hard links, clones or separate attribute streams.
- Reads of files that macOS compressed.

The library opens only the first volume of a container.

## Tests

- There are unit tests and tests on disk images. Some tests stop the power at each write of a commit.
- `apfsck` examines the images that the library writes. Refer to `tools/` in the repository.
- Other tests give damaged metadata to all the read and write functions: `cargo test -p totality-core --test hostile`.

## Stability

This library is not published. The API will change.

## License

MIT or Apache-2.0. You can select the license.
