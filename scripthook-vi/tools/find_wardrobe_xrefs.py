"""Find direct x86-64 calls and jumps to wardrobe-related game functions.

This scans executable PE sections and reports candidate addresses. Byte-level
matches require disassembly before they can be treated as instruction edges.
"""
import mmap
import argparse
from bisect import bisect_right
import struct

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("image")
parser.add_argument("target", nargs="*", type=lambda value: int(value, 16))
parser.add_argument("--owners", action="store_true", help="Include PE unwind function boundaries")
args = parser.parse_args()
targets = set(args.target) or {
    0x140CB4C50, 0x140D91EE0, 0x1436000D0, 0x1435FFFF0
}

with open(args.image, "rb") as source, mmap.mmap(source.fileno(), 0, access=mmap.ACCESS_READ) as image:
    pe = struct.unpack_from("<I", image, 0x3C)[0]
    sections = struct.unpack_from("<H", image, pe + 6)[0]
    optional_size = struct.unpack_from("<H", image, pe + 20)[0]
    image_base = struct.unpack_from("<Q", image, pe + 24 + 24)[0]
    table = pe + 24 + optional_size
    unwind = []
    if args.owners:
        for index in range(sections):
            entry = table + 40 * index
            if image[entry:entry + 8].rstrip(b"\0") != b".pdata":
                continue
            virtual_size, _, raw_size, raw_offset = struct.unpack_from("<IIII", image, entry + 8)
            end = min(raw_offset + min(virtual_size, raw_size), len(image))
            unwind = sorted((start, stop) for start, stop, _ in struct.iter_unpack(
                "<III", image[raw_offset:end - (end - raw_offset) % 12]) if start and stop > start)
            break
    starts = [start for start, _ in unwind]
    for index in range(sections):
        entry = table + 40 * index
        virtual_address, raw_size, raw_offset = struct.unpack_from("<III", image, entry + 12)
        flags = struct.unpack_from("<I", image, entry + 36)[0]
        if not flags & 0x20000000:
            continue
        end = min(raw_offset + raw_size, len(image))
        for opcode in (b"\xe8", b"\xe9"):
            at = raw_offset
            while True:
                at = image.find(opcode, at, end)
                if at < 0 or at + 5 > end:
                    break
                source_va = image_base + virtual_address + at - raw_offset
                dest = source_va + 5 + struct.unpack_from("<i", image, at + 1)[0]
                if dest in targets:
                    label = ""
                    if args.owners:
                        rva = source_va - image_base
                        owner = bisect_right(starts, rva) - 1
                        if owner >= 0 and rva < unwind[owner][1]:
                            begin, stop = unwind[owner]
                            label = f" owner={begin + image_base:016X} end={stop + image_base:016X}"
                    print(f"{source_va:016X} -> {dest:016X} opcode={opcode.hex()}{label}")
                at += 1
