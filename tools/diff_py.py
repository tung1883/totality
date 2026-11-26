"""Differential test: run identical put/rm operations with the Python reference and the Rust CLI on copies of
an image, then compare the resulting images byte for byte (timestamps are injected, so layouts must match).

  python tools/diff_py.py D:/VM/d_default.img [--files 1500] [--big-mb 0]

Needs the release CLI (cargo build --release) and legacy-python (set LEGACY_PYTHON if it is not at ../../apfs-reader/legacy-python).
"""
import argparse, os, random, shutil, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.environ.get("LEGACY_PYTHON") or os.path.join(HERE, "..", "..", "apfs-reader", "legacy-python"))
import apfs_fs as F  # noqa: E402

CLI = os.path.join(HERE, "..", "target", "release", "totality-cli.exe")
NOW = 1750000000123456789


def make_tree(root, nfiles, big_mb):
    random.seed(7)
    t = 1700000000
    for i in range(nfiles):
        d = os.path.join(root, f"d{i % 5}", f"s{i % 3}")
        os.makedirs(d, exist_ok=True)
        p = os.path.join(d, f"file_{i:05d}_\u00e9.txt")
        with open(p, "wb") as f:
            f.write(os.urandom(random.choice([0, 1, 100, 4096, 4097, 20000])))
        os.utime(p, ns=((t + i) * 10**9 + 123456789,) * 2)
    if big_mb:
        p = os.path.join(root, "big.bin")
        with open(p, "wb") as f:
            for _ in range(big_mb):
                f.write(os.urandom(1 << 20))
        os.utime(p, ns=(t * 10**9 + 5,) * 2)
    for dp, _, _ in os.walk(root):
        os.utime(dp, ns=((t + 99) * 10**9 + 7,) * 2)


def py_put(img, src):
    fs = F.NativeFs(F.Device(img, writable=True), img + ".undo")
    fs.now = NOW
    mt = lambda p: os.stat(p).st_mtime_ns
    stack = [(src, fs.mkdir(fs.ensure_dirs("/"), os.path.basename(src), mt(src)))]
    while stack:
        s, ino = stack.pop()
        for e in sorted(os.scandir(s), key=lambda e: e.name):
            if e.is_dir(follow_symlinks=False):
                stack.append((e.path, fs.mkdir(ino, e.name, mt(e.path))))
            elif e.is_file(follow_symlinks=False):
                fs.create_file(ino, e.name, e.path, mt(e.path))
    fs.commit()


def py_rm(img, target):
    fs = F.NativeFs(F.Device(img, writable=True), img + ".undo")
    fs.now = NOW + 1
    fs.delete_path(target)
    fs.commit()


def cli(*args):
    env = dict(os.environ, MSYS_NO_PATHCONV="1")
    subprocess.run([CLI, *args], check=True, stdout=subprocess.DEVNULL, env=env)


def same(a, b):
    with open(a, "rb") as x, open(b, "rb") as y:
        while True:
            p, q = x.read(1 << 22), y.read(1 << 22)
            if p != q:
                return False
            if not p:
                return True


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("image")
    ap.add_argument("--files", type=int, default=1500)
    ap.add_argument("--big-mb", type=int, default=0)
    a = ap.parse_args()
    tmp = tempfile.mkdtemp(prefix="diffpy-")
    src = os.path.join(tmp, "data")
    make_tree(src, a.files, a.big_mb)
    py, rs = os.path.join(tmp, "py.img"), os.path.join(tmp, "rs.img")
    shutil.copy(a.image, py); shutil.copy(a.image, rs)
    py_put(py, src); cli("put", "--image", rs, src, "/", "--now", str(NOW))
    ok = same(py, rs); print("put :", "IDENTICAL" if ok else "DIFFERENT")
    bad = not ok
    for target in ("/data/d1", "/data"):
        p2, r2 = os.path.join(tmp, "p2.img"), os.path.join(tmp, "r2.img")
        shutil.copy(py, p2); shutil.copy(rs, r2)
        py_rm(p2, target); cli("rm", "--image", r2, target, "--now", str(NOW + 1))
        ok = same(p2, r2); print(f"rm {target}:", "IDENTICAL" if ok else "DIFFERENT"); bad |= not ok
    shutil.rmtree(tmp, ignore_errors=True)
    sys.exit(1 if bad else 0)


main()
