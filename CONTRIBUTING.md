# Contributing to Totality

Thank you for helping.

## Reporting a disk problem

**Stop writing to the disk and keep a copy if you can.** Then open an issue with:

- what you did and the exact message;
- Settings > About > *Copy diagnostics* (read it before pasting: it can name your drives and folders);
- how the disk was formatted, and by which macOS version if you know.

Never attach a disk image that holds personal files.

## Proposing a change

Open an issue first for anything larger than a small fix. Anything that writes
to a disk needs a test that shows what happens when the power goes in the
middle.

## Pull requests

- One change per pull request.
- Tests pass (see [Developing](HACKING.md)).
- Say how you tried it by hand.
- Be able to explain every line you send.
