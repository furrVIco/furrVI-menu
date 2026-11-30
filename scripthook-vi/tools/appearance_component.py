"""Read the player appearance component using the game's slot-9 resolver."""
import argparse
import ctypes
from ctypes import wintypes
import re
import struct
from pathlib import Path


def resolve(read, image_base, player_global):
    def value(address, fmt):
        return struct.unpack(fmt, read(address, struct.calcsize(fmt)))[0]

    player = value(player_global, "<Q")
    if not player:
        return None, "Player entity is unavailable"
    entity = value(player + 0x9C, "<I")
    if (entity & 0x3E0000) != 0x80000:
        return None, f"Entity {entity:08X} uses another world"

    stride = value(image_base + 0xABBE024, "<I")
    slots = value(image_base + 0xABBE030, "<Q")
    pool = value(image_base + 0xABBE040, "<Q")
    if stride <= 9 or not slots or not pool:
        return None, "Component tables are unavailable"
    index = value(slots + 2 * ((entity & 0x1FFFF) * stride + 9), "<H")
    if index == 0xFFFF:
        return None, "Entity lacks appearance component slot 9"

    pool_base = value(pool + 0x90, "<Q")
    pool_stride = value(pool + 0x98, "<Q")
    if not pool_base or not 0x38 <= pool_stride <= 0x10000:
        return None, "Unexpected appearance pool layout"
    component = pool_base + index * pool_stride
    if value(component + 8, "<Q") & ~0xF != player:
        return None, "Appearance component owner does not match the player"
    if value(player_global, "<Q") != player or value(player + 0x9C, "<I") != entity:
        return None, "Player entity changed during the read"
    return {"player": player, "entity": entity, "component": component, "state": component + 0x30}, None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pid", type=int)
    parser.add_argument("log", type=Path)
    args = parser.parse_args()
    log = args.log.read_text(encoding="utf-8", errors="replace")
    anchors = re.findall(r"native base global ([0-9A-Fa-f]+)", log)
    player_globals = re.findall(r"player ped global ([0-9A-Fa-f]+)", log)
    if not anchors or not player_globals:
        parser.error("The log is missing the mapped title or player addresses")
    image_base = int(anchors[-1], 16) - 0x98C1810

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.ReadProcessMemory.argtypes = [wintypes.HANDLE, ctypes.c_void_p, ctypes.c_void_p,
                                         ctypes.c_size_t, ctypes.POINTER(ctypes.c_size_t)]
    kernel.ReadProcessMemory.restype = wintypes.BOOL
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    process = kernel.OpenProcess(0x0010 | 0x1000, False, args.pid)
    if not process:
        raise ctypes.WinError(ctypes.get_last_error())

    def read(address, size):
        if not 0x10000 <= address <= 0x800000000000 - size:
            raise ValueError(f"Invalid mapped address {address:#x}")
        data = ctypes.create_string_buffer(size)
        done = ctypes.c_size_t()
        if not kernel.ReadProcessMemory(process, address, data, size, ctypes.byref(done)) or done.value != size:
            raise OSError(f"Could not read {size} bytes at {address:#x}")
        return data.raw

    try:
        pe = image_base + struct.unpack("<I", read(image_base + 0x3C, 4))[0]
        if read(image_base, 2) != b"MZ" or read(pe, 4) != b"PE\0\0":
            parser.error("This process does not contain the title image from the log")
        if struct.unpack("<I", read(pe + 8, 4))[0] != 1794606036:
            parser.error("Unsupported title build")
        result, error = resolve(read, image_base, int(player_globals[-1], 16))
        if error:
            parser.exit(1, error + "\n")
        print(" ".join(f"{key}={value:#x}" for key, value in result.items()))
    finally:
        kernel.CloseHandle(process)


if __name__ == "__main__":
    main()
