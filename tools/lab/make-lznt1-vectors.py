#!/usr/bin/env python3
"""Writes test vectors for the LZNT1 decoder, made by Windows' own compressor (RtlCompressBuffer), so the decoder is checked against
Microsoft's implementation and not against an encoder written from the same reading of the format. Needs Windows, no administrator rights.

    python tools/lab/make-lznt1-vectors.py crates/totality-recover/tests/data/lznt1

For each vector NAME it writes NAME.raw (the original bytes) and NAME.lznt1 (what Windows made of them).
"""
import ctypes
import os
import random
import sys

ntdll = ctypes.WinDLL("ntdll")
FORMAT = 2  # COMPRESSION_FORMAT_LZNT1, standard engine


def compress(data: bytes) -> bytes:
    ws, frag = ctypes.c_ulong(), ctypes.c_ulong()
    assert ntdll.RtlGetCompressionWorkSpaceSize(FORMAT, ctypes.byref(ws), ctypes.byref(frag)) == 0
    work = ctypes.create_string_buffer(ws.value)
    out = ctypes.create_string_buffer(len(data) + len(data) // 8 + 4096)
    final = ctypes.c_ulong()
    status = ntdll.RtlCompressBuffer(FORMAT, data, len(data), out, len(out), 4096, ctypes.byref(final), work)
    assert status == 0, hex(status)
    return out.raw[: final.value]


def decompress(comp: bytes, size: int) -> bytes:
    out = ctypes.create_string_buffer(size)
    final = ctypes.c_ulong()
    status = ntdll.RtlDecompressBuffer(FORMAT, out, size, comp, len(comp), ctypes.byref(final))
    assert status == 0, hex(status)
    return out.raw[: final.value]


def vectors():
    rnd = random.Random(1234)
    words = "the quick brown fox jumps over a lazy dog while recovery tools read old clusters and rebuild names".split()
    text = lambda n: (" ".join(rnd.choice(words) for _ in range(n // 4 + 16))).encode()[:n]
    noise = lambda n: bytes(rnd.randrange(256) for _ in range(n))
    yield "text64k", text(65536)
    yield "zeros64k", bytes(65535) + b"\x01"  # not all zeros: Windows answers an all-zero buffer with a special status instead of data
    yield "random8k", noise(8192)
    yield "mixed", text(16384) + noise(8192) + bytes(16384)
    yield "one-chunk", text(4096)
    yield "short", text(37)
    yield "one-byte", b"A"
    yield "repeat-run", b"ab" * 3000
    yield "counter", bytes((i * 7) % 251 for i in range(20000))
    yield "partial-chunk", text(4096 + 1000)


def main(out):
    os.makedirs(out, exist_ok=True)
    for name, raw in vectors():
        comp = compress(raw)
        assert decompress(comp, len(raw)) == raw, name  # Windows agrees with itself
        open(os.path.join(out, name + ".raw"), "wb").write(raw)
        open(os.path.join(out, name + ".lznt1"), "wb").write(comp)
        print(f"{name:14} {len(raw):6} -> {len(comp):6}")


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "lznt1-vectors")
