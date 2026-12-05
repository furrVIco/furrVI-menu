"""Turns an uncompressed SWF into the GFX file the game loads: signature "GFX", an ExporterInfo tag
(code 1000) right after the header, as the game's own movies have, and no SetBackgroundColor tag
(the movie is drawn over the game). Usage: python3 swf2gfx.py in.swf out.gfx"""
import struct
import sys


def compact_font_offsets(font):
    """Use the SWF short offset table when all glyphs and the code table fit."""
    wide_offsets = 0x08
    if len(font) < 7 or not font[2] & wide_offsets:
        return font
    glyph_count_pos = 5 + font[4]  # font ID, flags, language and length-prefixed name
    if glyph_count_pos + 2 > len(font):
        return font
    glyph_count, = struct.unpack_from("<H", font, glyph_count_pos)
    table = glyph_count_pos + 2
    count = glyph_count + 1  # one offset per glyph, followed by CodeTableOffset
    if not glyph_count or table + 4 * count > len(font):
        return font
    offsets = struct.unpack_from(f"<{count}I", font, table)
    saved = 2 * count
    if min(offsets) < 4 * count or max(offsets) > min(len(font) - table, 0xffff + saved):
        return font
    header = bytearray(font[:table])
    header[2] &= ~wide_offsets
    return bytes(header) + struct.pack(f"<{count}H", *(o - saved for o in offsets)) + font[table + 4 * count:]

def main(src, dst):
    d = open(src, "rb").read()
    if d[:3] != b"FWS":
        sys.exit("expected an uncompressed SWF (FWS)")
    nbits = d[8] >> 3
    header_end = 8 + (5 + 4 * nbits + 7) // 8 + 4  # RECT, frame rate, frame count
    # ExporterInfo: tag 1000, length 10: u16 version 0x010A, u32 flags 0, u16 bitmap format 0,
    # two empty strings.
    exporter = (1000 << 6 | 10).to_bytes(2, "little") + bytes([0x0A, 0x01, 0, 0, 0, 0, 0, 0, 0, 0])
    tags, o = [], header_end
    while o < len(d):
        h = int.from_bytes(d[o:o + 2], "little")
        code, length = h >> 6, h & 63
        o += 2
        if length == 63:
            length = int.from_bytes(d[o:o + 4], "little")
            o += 4
        payload = o
        o += length
        if code != 9:  # SetBackgroundColor
            body = d[payload:o]
            if code == 75:  # DefineFont3
                body = compact_font_offsets(body)
            length = len(body)
            tags.append(struct.pack("<H", (code << 6) | min(length, 63)))
            if length >= 63:
                tags.append(struct.pack("<I", length))
            tags.append(body)
        if code == 0:
            break
    body = d[8:header_end] + exporter + b"".join(tags)
    out = b"GFX" + d[3:4] + (8 + len(body)).to_bytes(4, "little") + body
    open(dst, "wb").write(out)

if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
