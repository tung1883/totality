#!/usr/bin/env python3
"""Scores several recovery tools on the same lab disks and prints one table.

    compare.py LAB_DIR [--run-totality] [--run-external] [--only NAME,NAME]

Each tool's output for a disk lives in LAB_DIR/compare/<tool>/<disk>/ (the folder a tool recovered into). Folders that do
not exist are skipped. With --run-totality, Totality's own recovery is run first, on every disk, into
LAB_DIR/compare/totality/<disk>/ (everything it finds, whatever its rating, plus the signature search).
--run-external also runs The Sleuth Kit (fls -d, icat) and PhotoRec (free space of the partition) from LAB_TOOLS
(default D:\\re-work\\ext). A tool counts a file as recovered only when the bytes are right (sha256); a recovered file with the right name but the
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
TOOLS = ("totality", "sleuthkit", "photorec", "dmde", "recuva")
EXT = os.environ.get("LAB_TOOLS", r"D:\re-work\ext")
TSK = os.path.join(EXT, "tsk", "sleuthkit-4.15.0-win32", "bin")
PHOTOREC = os.path.join(EXT, "testdisk", "testdisk-7.2", "photorec_win.exe")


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
    os.makedirs(out, exist_ok=True)  # a run that recovers nothing still gets a row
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


def image_of(lab, name):
    return next((os.path.join(lab, name + e) for e in (".vhd", ".img") if os.path.exists(os.path.join(lab, name + e))), None)


def partition_of(image):
    """(start, length) in 512-byte sectors of the first real partition, from The Sleuth Kit's mmls; None for a bare volume."""
    import re
    r = subprocess.run([os.path.join(TSK, "mmls.exe"), image], capture_output=True, text=True)
    for line in r.stdout.splitlines():
        m = re.match(r"^\d+:\s+\S+\s+(\d+)\s+(\d+)\s+(\d+)\s+(.*)$", line)
        if m and not re.match(r"(Unallocated|GPT Header|Partition Table|Safety Table|Primary|Meta)", m.group(4)):
            return int(m.group(1)), int(m.group(3))
    return None


def run_sleuthkit(lab, name):
    """fls -d lists deleted entries, icat copies each by its record number. Sleuth Kit has no APFS undelete, so APFS is skipped."""
    image = image_of(lab, name)
    out = os.path.join(lab, "compare", "sleuthkit", name)
    shutil.rmtree(out, ignore_errors=True)
    part = partition_of(image)
    if part is None:
        return None, set()
    os.makedirs(out, exist_ok=True)  # a tool that finds nothing still gets a row
    start = str(part[0])
    t0 = time.time()
    r = subprocess.run([os.path.join(TSK, "fls.exe"), "-r", "-d", "-p", "-o", start, image], capture_output=True, text=True, errors="replace")
    flagged = set()
    for line in r.stdout.splitlines():
        head, _, path = line.partition(":\t")
        parts = head.split()
        if len(parts) < 3 or not path or "d" in parts[0].split("/"):
            continue
        inode = parts[-1]
        realloc = "(realloc)" in inode
        inode = inode.replace("(realloc)", "")
        rel = [p for p in path.replace("\\", "/").split("/") if p not in ("", ".", "..")]
        dest = os.path.join(out, *rel)
        try:
            os.makedirs(os.path.dirname(dest), exist_ok=True)
            with open(dest, "wb") as f:
                subprocess.run([os.path.join(TSK, "icat.exe"), "-o", start, image, inode], stdout=f, stderr=subprocess.DEVNULL)
        except OSError:
            continue  # a name that clashes with an earlier entry: Sleuth Kit's list is kept as far as it goes
        if realloc:
            flagged.add("/".join(rel))
    return time.time() - t0, flagged


def run_photorec(lab, name):
    """PhotoRec on the partition cut out of the disk, free space only (its normal use after choosing a partition)."""
    image = image_of(lab, name)
    out = os.path.join(lab, "compare", "photorec", name)
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(out, exist_ok=True)
    part = partition_of(image)
    if part is None:
        shutil.rmtree(out, ignore_errors=True)
        return None, set()  # a bare volume image (APFS): PhotoRec cannot use its file system
    tmp = os.path.join(lab, "compare", "tmp")
    os.makedirs(tmp, exist_ok=True)
    target = os.path.join(tmp, name + ".part.img")
    with open(image, "rb") as src, open(target, "wb") as dst:
        if part:
            src.seek(part[0] * 512)
            left = part[1] * 512
        else:
            left = os.path.getsize(image)
        while left > 0:
            blk = src.read(min(left, 1 << 22))
            if not blk:
                break
            dst.write(blk)
            left -= len(blk)
    t0 = time.time()
    subprocess.run([PHOTOREC, "/d", out + os.sep, "/cmd", target, "partition_none,fileopt,everything,enable,freespace,search"], capture_output=True, text=True, timeout=600)
    os.remove(target)
    return time.time() - t0, set()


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
            elif tool == "sleuthkit" and "--run-external" in args:
                seconds, flagged = run_sleuthkit(lab, name)
            elif tool == "photorec" and "--run-external" in args:
                seconds, flagged = run_photorec(lab, name)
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
