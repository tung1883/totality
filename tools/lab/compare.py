#!/usr/bin/env python3
"""Scores several recovery tools on the same lab disks and prints one table.

    compare.py LAB_DIR [--run-totality] [--only NAME,NAME]

Each tool's output for a disk lives in LAB_DIR/compare/<tool>/<disk>/ (the folder a tool recovered into). Folders that do
not exist are skipped. With --run-totality, Totality's own recovery is run first, on every disk, into
LAB_DIR/compare/totality/<disk>/ (everything it finds, whatever its rating, plus the signature search).
A tool counts a file as recovered only when the bytes are right (sha256); a recovered file with the right name but the
wrong bytes is "damaged", and "silent" means the tool gave no sign of it (Totality's own flags are read from its report).
"""
import os
import shutil
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from score import score  # noqa: E402

CLI = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "target", "release", "totality-cli.exe")
TOOLS = ("totality", "dmde", "recuva")


def disks(lab):
    names = set()
    for f in os.listdir(lab):
        if f.endswith(".deleted.tsv"):
            names.add(f[: -len(".deleted.tsv")])
    return sorted(n for n in names if any(os.path.exists(os.path.join(lab, n + e)) for e in (".vhd", ".img")))


def run_totality(lab, name):
    image = next(os.path.join(lab, name + e) for e in (".vhd", ".img") if os.path.exists(os.path.join(lab, name + e)))
    out = os.path.join(lab, "compare", "totality", name)
    shutil.rmtree(out, ignore_errors=True)
    t0 = time.time()
    r = subprocess.run([CLI, "recover", "copy", "--image", image, "--out", out, "--carve", "--rating", "intact,likely,partly,overwritten,unknown"], capture_output=True, text=True)
    flagged = set()
    for line in r.stdout.splitlines():
        # "ok      likely      path  DAMAGED: why" / "SUSPECT: ..." : a flag is a rating below intact or a warning inside
        if line[:8].strip() in ("ok", "PARTIAL"):
            rest = line[8:].lstrip().split(None, 1)
            if len(rest) == 2 and (rest[0] != "intact" or "DAMAGED:" in rest[1] or "SUSPECT:" in rest[1]):
                flagged.add(rest[1].split("  ")[0].strip())
    return time.time() - t0, flagged


def main():
    args = sys.argv[1:]
    if not args:
        sys.exit(__doc__)
    lab = args[0]
    only = None
    if "--only" in args:
        only = set(args[args.index("--only") + 1].split(","))
    names = [n for n in disks(lab) if only is None or n in only]
    rows = []
    for name in names:
        deleted = os.path.join(lab, name + ".deleted.tsv")
        for tool in TOOLS:
            seconds, flagged = None, set()
            if tool == "totality" and "--run-totality" in args:
                seconds, flagged = run_totality(lab, name)
            folder = os.path.join(lab, "compare", tool, name)
            if not os.path.isdir(folder):
                continue
            r = score(deleted, folder, flagged)
            rows.append((name, tool, r, seconds))
    print(f"{'disk':20} {'tool':9} {'expected':>8} {'right':>6} {'damaged':>8} {'silent':>7} {'missing':>8} {'extra':>6} {'seconds':>8}")
    for name, tool, r, secs in rows:
        print(f"{name:20} {tool:9} {r['expected']:8} {r['right']:6} {r['damaged']:8} {len(r['silent']):7} {len(r['missing']):8} {r['extra']:6} {'' if secs is None else f'{secs:8.1f}'}")
    print("\nright = bytes identical to the original; damaged = right name, wrong bytes; silent = damaged and the tool did not say so")


if __name__ == "__main__":
    main()
