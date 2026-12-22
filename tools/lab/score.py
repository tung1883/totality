#!/usr/bin/env python3
"""Scores a recovery run against the lab's ground truth.

    score.py NAME.deleted.tsv RECOVERED_DIR [--claimed-damaged damaged.txt]

NAME.deleted.tsv holds the files that should come back (F, path, size, sha256). RECOVERED_DIR is where the tool put its
output; a file counts when its relative path matches, or, if the tool lost the folder names, when its sha256 matches
any expected file. Prints counts and the files that were recovered but differ, so a tool that claims "recovered" for
damaged files shows up. `--claimed-damaged` is a text file with one relative path per line that the tool itself flagged.
"""
import argparse
import hashlib
import os
import sys


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while block := f.read(1 << 20):
            h.update(block)
    return h.hexdigest()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("deleted")
    ap.add_argument("recovered")
    ap.add_argument("--claimed-damaged")
    args = ap.parse_args()

    expected = {}
    for line in open(args.deleted, encoding="utf-8"):
        parts = line.rstrip("\n").split("\t")
        if len(parts) >= 4 and parts[0] == "F":
            expected[parts[1]] = (int(parts[2]), parts[3])
    by_hash = {}
    for path, (size, digest) in expected.items():
        by_hash.setdefault(digest, []).append(path)

    claimed = set()
    if args.claimed_damaged:
        claimed = {l.strip().replace("\\", "/") for l in open(args.claimed_damaged, encoding="utf-8") if l.strip()}

    found = {}
    for root, _, names in os.walk(args.recovered):
        for name in names:
            full = os.path.join(root, name)
            found[os.path.relpath(full, args.recovered).replace("\\", "/")] = full

    ok = right_name_wrong_data = 0
    matched_expected = set()
    wrong, silent = [], []
    for rel, full in found.items():
        # match by path, also with one leading folder from the tool (e.g. "recovered/docs/a.txt")
        key = next((p for p in expected if rel == p or rel.endswith("/" + p)), None)
        digest = sha256(full)
        if key is not None:
            if digest == expected[key][1]:
                ok += 1
                matched_expected.add(key)
            else:
                right_name_wrong_data += 1
                wrong.append(key)
                if key not in claimed:
                    silent.append(key)
        elif digest in by_hash:
            ok += 1
            matched_expected.update(by_hash[digest][:1])

    missing = [p for p in expected if p not in matched_expected and p not in wrong]
    total = len(expected)
    print(f"expected files:                  {total}")
    print(f"recovered with the right data:   {ok}  ({100 * ok / total:.1f} %)" if total else "no expected files")
    print(f"recovered but damaged:           {right_name_wrong_data}")
    print(f"  of those, not flagged by tool: {len(silent)}   <- false 'recovered' claims")
    print(f"not recovered:                   {len(missing)}")
    extra = len(found) - ok - right_name_wrong_data
    print(f"extra files (not in the list):   {max(extra, 0)}")
    for p in silent[:10]:
        print("  damaged and unflagged:", p)
    return 0 if ok == total else 1


if __name__ == "__main__":
    sys.exit(main())
