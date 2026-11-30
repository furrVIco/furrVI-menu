"""Read-only search for wardrobe item IDs near the live player object."""
import argparse
import ctypes
from ctypes import wintypes
import json
import re
import struct
from collections import deque

parser = argparse.ArgumentParser()
parser.add_argument("pid", type=int)
parser.add_argument("looks")
parser.add_argument("--root-address", type=lambda x: int(x, 0), default=0x14AB56E38)
parser.add_argument("--limit", type=int, default=2500)
parser.add_argument("--depth", type=int, default=2)
parser.add_argument("--all-slots", action="store_true")
parser.add_argument("--max-matches", type=int, default=100)
parser.add_argument("--log", help="Find the relocated player global in a live SHVI log")
parser.add_argument("--output", help="Write all observed matches to a JSON snapshot")
args = parser.parse_args()

kernel = ctypes.WinDLL("kernel32", use_last_error=True)
kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
kernel.OpenProcess.restype = wintypes.HANDLE
kernel.ReadProcessMemory.argtypes = [wintypes.HANDLE, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.POINTER(ctypes.c_size_t)]
kernel.ReadProcessMemory.restype = wintypes.BOOL
kernel.CloseHandle.argtypes = [wintypes.HANDLE]
handle = kernel.OpenProcess(0x0010 | 0x1000, False, args.pid)
if not handle:
    raise ctypes.WinError(ctypes.get_last_error())

def read(address, size):
    buf = ctypes.create_string_buffer(size)
    done = ctypes.c_size_t()
    if not kernel.ReadProcessMemory(handle, address, buf, size, ctypes.byref(done)):
        return b""
    return buf.raw[:done.value]

try:
    with open(args.looks, encoding="utf-8-sig") as source:
        look = json.load(source)["look"]
    items = {}
    for outfit in look["outfits"]:
        for part in outfit["parts"]:
            if part.get("item") and (args.all_slots or part.get("slot") in ("top", "bottom", "outer", "dress", "full", "fullbody")):
                item = int(part["item"], 16)
                if item:
                    items[item] = (part["slot"], part.get("drawable", ""))
    root_address = args.root_address
    if args.log:
        with open(args.log, encoding="utf-8", errors="replace") as log:
            globals_found = re.findall(r"player ped global\s+([0-9a-fA-F]+)", log.read())
        if not globals_found:
            raise RuntimeError("No player-global address found in the SHVI log")
        root_address = int(globals_found[-1], 16)
    raw = read(root_address, 8)
    if len(raw) != 8:
        raise RuntimeError("Cannot read the player pointer global")
    root, = struct.unpack("<Q", raw)
    if not root:
        raise RuntimeError("The player pointer is null")
    print(f"root={root:#x} candidate_items={len(items)}")
    queue = deque([(root, "player", 0)])
    seen = set()
    found = 0
    matches = []
    while queue and len(seen) < args.limit:
        address, path, depth = queue.popleft()
        if address in seen or address < 0x10000 or address >= 0x800000000000:
            continue
        seen.add(address)
        data = read(address, 4096)
        if len(data) < 8:
            continue
        for offset in range(0, len(data) - 3, 4):
            word, = struct.unpack_from("<I", data, offset)
            if word in items:
                slot, drawable = items[word]
                matches.append({"path": path, "address": f"{address + offset:#x}", "offset": offset, "item": f"{word:08x}", "slot": slot, "drawable": drawable})
                if found < args.max_matches:
                    print(f"match path={path}+{offset:#x} item={word:08x} slot={slot} drawable={drawable}")
                found += 1
        if depth >= args.depth:
            continue
        for offset in range(0, min(len(data), 2048) - 7, 8):
            child, = struct.unpack_from("<Q", data, offset)
            if 0x10000 <= child < 0x800000000000 and child % 8 == 0 and child not in seen:
                queue.append((child, f"{path}+{offset:#x}", depth + 1))
    print(f"objects_checked={len(seen)} pending={len(queue)} matches={found}")
    if args.output:
        with open(args.output, "w", encoding="utf-8") as output:
            json.dump({"pid": args.pid, "root_global": f"{root_address:#x}", "root": f"{root:#x}", "objects_checked": len(seen), "pending": len(queue), "matches": matches}, output, indent=2)
finally:
    kernel.CloseHandle(handle)
