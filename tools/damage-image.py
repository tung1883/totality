#!/usr/bin/env python3
"""Damages a copy of an APFS image on purpose, to show that the checker can fail.

One byte is flipped in every node of the file tree, old copies included, so the live one is among
them. Usage: damage-image.py image.img
"""
import struct
import sys

BLOCK = 4096
BTREE_TYPES = (2, 3)  # tree root, tree node
FILE_TREE = 0x0E

changed = 0
with open(sys.argv[1], "r+b") as image:
    offset = 0
    while block := image.read(BLOCK):
        if len(block) == BLOCK:
            kind, subtype = struct.unpack_from("<II", block, 24)
            if kind & 0xFFFF in BTREE_TYPES and subtype == FILE_TREE:
                image.seek(offset + 100)
                image.write(bytes([block[100] ^ 0xFF]))
                changed += 1
        offset += BLOCK
        image.seek(offset)
print(f"damaged {changed} file tree nodes")
sys.exit(0 if changed else 1)
