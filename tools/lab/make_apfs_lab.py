#!/usr/bin/env python3
"""Makes an APFS lab image: a container with a folder of known files that was then deleted.

    make_apfs_lab.py TEMPLATE.img OUT_DIR NAME [--seed N] [--real] [--no-old-nodes]

--real writes real JPEG, PNG, ZIP, DOCX and PDF files (random pixels and bytes) instead of random data, so the signature search has
something to find; --no-old-nodes skips putting the old tree nodes back, which leaves only the files' data on the disk.

Totality's own writer reuses blocks at once, so it leaves no old tree nodes behind the way macOS does. To get the same
situation, the image is saved before the delete, and the file-tree and ownership nodes of that older state are copied into
free blocks of the final image with a lower transaction number (and a recomputed checksum), like the leftovers of a
copy-on-write delete. The files' data blocks stay where they were.

Writes OUT_DIR/NAME.img, NAME.manifest.tsv and NAME.deleted.tsv (F, path, size, sha256).
"""
import hashlib
import os
import random
import shutil
import struct
import subprocess
import sys
import tempfile

BS = 4096
CLI = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "target", "release", "totality-cli.exe")


def fletcher(block):
    s1 = s2 = 0
    for (w,) in struct.iter_unpack("<I", block[8:]):
        s1 += w
        s2 += s1
    s1 %= 0xFFFFFFFF
    s2 %= 0xFFFFFFFF
    low = 0xFFFFFFFF - (s1 + s2) % 0xFFFFFFFF
    high = 0xFFFFFFFF - (s1 + low) % 0xFFFFFFFF
    return high << 32 | low


def is_tree_node(block):
    ty, sub = struct.unpack_from("<II", block, 24)
    return ty & 0xFFFF in (2, 3) and sub in (0x0E, 0x0F) and struct.unpack_from("<Q", block)[0] == fletcher(block)


def real_file(rng, ext, size):
    """A valid file of about `size` bytes with the given format."""
    import io
    import zipfile
    from PIL import Image
    if ext in ("jpg", "png"):
        side = max(16, int((size * (1.0 if ext == "jpg" else 0.4) / 3) ** 0.5))
        img = Image.frombytes("RGB", (side, side), rng.randbytes(side * side * 3))
        buf = io.BytesIO()
        img.save(buf, "JPEG" if ext == "jpg" else "PNG", quality=90)
        return buf.getvalue()
    if ext in ("zip", "docx"):
        names = ["a.bin", "b.bin"] if ext == "zip" else ["word/document.xml", "word/styles.xml", "[Content_Types].xml"]
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
            for n in names:
                z.writestr(n, rng.randbytes(max(64, size // len(names))))
        return buf.getvalue()
    body = (" ".join(rng.choice(["alpha", "beta", "report", "budget"]) for _ in range(max(10, size // 7)))).encode()
    return b"%PDF-1.4\n1 0 obj << /Length " + str(len(body)).encode() + b" >> stream\n" + body + b"\nendstream endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n"


def run(*args):
    r = subprocess.run([CLI, *args], capture_output=True, text=True)
    if r.returncode != 0:
        sys.exit(f"{' '.join(args)} failed: {r.stdout}{r.stderr}")


def main():
    template, out_dir, name = sys.argv[1:4]
    seed = int(sys.argv[sys.argv.index("--seed") + 1]) if "--seed" in sys.argv else 1
    real = "--real" in sys.argv
    old_nodes = "--no-old-nodes" not in sys.argv
    rng = random.Random(seed)
    os.makedirs(out_dir, exist_ok=True)
    work = tempfile.mkdtemp(prefix="apfslab-")
    try:
        top = "backup-2"
        files = {}
        base = os.path.join(work, top)
        for i in range(24):
            sub = rng.choice(["", "a", "a/b", "c"])
            size = rng.choice([300, 5_000, 40_000, 300_000, 2_500_000]) + rng.randint(0, 999)
            ext = rng.choice(["jpg", "png", "zip", "docx", "pdf"]) if real else "dat"
            rel = "/".join(p for p in (top, sub, f"file_{i:03}.{ext}") if p)
            path = os.path.join(work, *rel.split("/"))
            os.makedirs(os.path.dirname(path), exist_ok=True)
            data = real_file(rng, ext, size) if real else rng.randbytes(size)
            size = len(data)
            open(path, "wb").write(data)
            files[rel] = (size, hashlib.sha256(data).hexdigest())

        final = os.path.join(out_dir, f"{name}.img")
        before = os.path.join(work, "before.img")
        shutil.copyfile(template, final)
        run("put", "--image", final, base, "/")
        shutil.copyfile(final, before)
        run("rm", "--image", final, f"/{top}")

        a = open(before, "rb").read() if old_nodes else b""
        with open(final, "r+b") as f:
            b = f.read()
            free = [i for i in range(0, len(b), BS) if old_nodes and not any(b[i:i + BS])]
            used = 0
            for i in range(0, len(a), BS):
                blk = a[i:i + BS]
                if not any(blk) or blk == b[i:i + BS] or not is_tree_node(blk):
                    continue
                if not free:
                    sys.exit("no free block left to put an old node in")
                at = free.pop(rng.randrange(len(free)))
                old = bytearray(blk)
                xid = struct.unpack_from("<Q", old, 16)[0]
                struct.pack_into("<Q", old, 16, max(xid - 1, 0))  # an older version of the same object
                struct.pack_into("<Q", old, 0, fletcher(bytes(old)))
                f.seek(at)
                f.write(old)
                used += 1
        with open(os.path.join(out_dir, f"{name}.manifest.tsv"), "w", encoding="utf-8") as m, open(os.path.join(out_dir, f"{name}.deleted.tsv"), "w", encoding="utf-8") as d:
            for rel, (size, digest) in files.items():
                m.write(f"F\t{rel}\t{size}\t{digest}\n")
                d.write(f"F\t{rel}\t{size}\t{digest}\n")
        print(f"made {final}: {len(files)} files deleted, {used} old tree nodes put back into free blocks")
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
