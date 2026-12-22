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


def score(deleted_tsv, recovered_dir, claimed=()):
    """Counts for one recovery output against one ground truth. `claimed`: relative paths the tool itself flagged."""
    expected = {}
    for line in open(deleted_tsv, encoding="utf-8"):
        parts = line.rstrip("\n").split("\t")
        if len(parts) >= 4 and parts[0] == "F":
            expected[parts[1]] = (int(parts[2]), parts[3])
    by_hash = {}
    for path, (size, digest) in expected.items():
        by_hash.setdefault(digest, []).append(path)
    found = {}
    for root, _, names in os.walk(recovered_dir):
        for name in names:
            full = os.path.join(root, name)
            found[os.path.relpath(full, recovered_dir).replace("\\", "/")] = full
    matched, wrong, silent, extra = set(), [], [], 0
    for rel, full in found.items():
        key = next((p for p in expected if rel == p or rel.endswith("/" + p)), None)
        digest = sha256(full)
        if key is not None:
            if digest == expected[key][1]:
                matched.add(key)
            else:
                wrong.append(key)
                if key not in claimed and rel not in claimed:
                    silent.append(key)
        elif digest in by_hash:
            # the same bytes under another name (a signature search): counts once, for the first file not yet matched
            free = [p for p in by_hash[digest] if p not in matched]
            if free:
                matched.add(free[0])
        else:
            extra += 1
    wrong = [p for p in wrong if p not in matched]
    silent = [p for p in silent if p not in matched]
    missing = [p for p in expected if p not in matched and p not in wrong]
    return {"expected": len(expected), "right": len(matched), "damaged": len(wrong), "silent": silent, "missing": missing, "extra": extra}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("deleted")
    ap.add_argument("recovered")
    ap.add_argument("--claimed-damaged")
    args = ap.parse_args()
    claimed = set()
    if args.claimed_damaged:
        claimed = {l.strip().replace("\\", "/") for l in open(args.claimed_damaged, encoding="utf-8") if l.strip()}
    r = score(args.deleted, args.recovered, claimed)
    total = r["expected"]
    print(f"expected files:                  {total}")
    print(f"recovered with the right data:   {r['right']}  ({100 * r['right'] / total:.1f} %)" if total else "no expected files")
    print(f"recovered but damaged:           {r['damaged']}")
    print(f"  of those, not flagged by tool: {len(r['silent'])}   <- false 'recovered' claims")
    print(f"not recovered:                   {len(r['missing'])}")
    print(f"extra files (not in the list):   {r['extra']}")
    for p in r["silent"][:10]:
        print("  damaged and unflagged:", p)
    return 0 if r["right"] == total else 1


if __name__ == "__main__":
    sys.exit(main())
