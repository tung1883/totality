# totality-core

Reads and writes unencrypted, snapshot-free APFS volumes without macOS. It is the filesystem library of Totality.

**Back up first.** Writing to a filesystem can lose data. This library has been checked on a limited set of volumes.

## What it does

- Lists, reads, creates, renames, moves and deletes files and folders.
- Writes through an undo journal: an interrupted commit is rolled back the next time the volume is opened for writing. The journal carries checksums and the identity of its volume.
- `check()` walks the trees and counters.

## What it refuses

Encrypted, sealed, snapshotted and Fusion volumes, very large containers with chunk-info address blocks, deleting files with hard links, clones or separate attribute streams, and reading files compressed by macOS. Only the first volume of a container is opened.

## How it is checked

- Unit and image tests, among them power loss at every write of a commit.
- Written images are checked with `apfsck` (see `tools/` in the repository).
- Damaged metadata is thrown at every reader and writer: `cargo test -p totality-core --test hostile`.

## Stability

Not yet published; the API will change.

## License

MIT or Apache-2.0, at your choice.
