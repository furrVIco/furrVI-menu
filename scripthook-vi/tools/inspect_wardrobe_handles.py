"""Read-only inspection of the mapped Xbox player's wardrobe handle table."""
import argparse
import ctypes
from ctypes import wintypes
from pathlib import Path
import re
import struct

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('pid', type=int)
parser.add_argument('log', type=Path)
args = parser.parse_args()
log = args.log.read_text(encoding='utf-8', errors='replace')
anchors = re.findall(r'native base global ([0-9A-Fa-f]+)', log)
players = re.findall(r'player ped global ([0-9A-Fa-f]+)', log)
if not anchors or not players:
    raise SystemExit('Missing mapped-title addresses in log')
base = int(anchors[-1], 16) - 0x98C1810
player_global = int(players[-1], 16)
k = ctypes.WinDLL('kernel32', use_last_error=True)
k.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
k.OpenProcess.restype = wintypes.HANDLE
k.ReadProcessMemory.argtypes = [wintypes.HANDLE, ctypes.c_void_p, ctypes.c_void_p,
                                ctypes.c_size_t, ctypes.POINTER(ctypes.c_size_t)]
k.ReadProcessMemory.restype = wintypes.BOOL
k.CloseHandle.argtypes = [wintypes.HANDLE]
process = k.OpenProcess(0x1010, False, args.pid)
if not process:
    raise ctypes.WinError(ctypes.get_last_error())

def read(address, size):
    if not 0x10000 <= address <= 0x800000000000 - size:
        raise ValueError(f'Invalid address {address:#x}')
    buf = ctypes.create_string_buffer(size)
    done = ctypes.c_size_t()
    if not k.ReadProcessMemory(process, address, buf, size, ctypes.byref(done)) or done.value != size:
        raise OSError(f'Could not read {size} bytes at {address:#x}')
    return buf.raw

def value(address, fmt):
    return struct.unpack(fmt, read(address, struct.calcsize(fmt)))[0]

try:
    pe = base + value(base + 0x3c, '<I')
    if read(base, 2) != b'MZ' or read(pe, 4) != b'PE\0\0' or value(pe + 8, '<I') != 1794606036:
        raise SystemExit('Log and process do not match the expected game image')
    player = value(player_global, '<Q')
    if not player:
        raise SystemExit('Player not ready')
    entity = value(player + 0x9c, '<I')
    pool = value(base + 0xABB6918, '<Q')
    start, stride, capacity = struct.unpack('<QII', read(pool, 16))
    if not start or not stride or player < start or (player - start) % stride:
        raise SystemExit('Player is not aligned to the expected ped pool')
    index = (player - start) // stride
    if index >= capacity or index >= 0x1ffff:
        raise SystemExit('Player pool index outside bounds')
    info = value(pool + 0x28, '<Q')
    handle = index | (value(info + 4 * index, '<I') & 0xfffe0000)
    count = value(base + 0x78A34D4, '<I')
    if count > 65535:
        raise SystemExit('Unexpected wardrobe table size')
    print(f'player={player:#x} entity={entity:08x} ped_index={index} ped_handle={handle:08x} wardrobe_slots={count}')
    for i in range(count):
        address = base + 0x78A34D8 + i * 0x80
        e = read(address, 0x80)
        if not (e[0x7a] or e[0x7b] or e[0x7c] or e[0x7d]):
            continue
        generation = struct.unpack_from('<H', e, 0x78)[0]
        item_count = struct.unpack_from('<I', e, 0x4c)[0]
        item_pointer = struct.unpack_from('<Q', e, 0x50)[0]
        if item_count > 256:
            print(f'slot={i} INVALID item_count={item_count}')
            continue
        items = [f'{x:08x}/{y:08x}' for x,y in struct.iter_unpack('<II', read(item_pointer, item_count * 8))] if item_count else []
        marker = e[0x60]
        print(f'slot={i} handle={generation << 16 | i:08x} state={e[0x7a:0x7e].hex()} marker={marker:02x} '
              f'ped_marker_match={marker == (0x80 | (index & 0x7f))} items={items}')
    if value(player_global, '<Q') != player or value(player + 0x9c, '<I') != entity:
        print('WARNING: player changed during inspection')
finally:
    k.CloseHandle(process)
