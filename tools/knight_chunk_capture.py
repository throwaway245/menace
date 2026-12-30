#!/usr/bin/env python3
"""Join a server, capture raw Map Chunk (0x24) packets around spawn, and
dump their section palettes offline.

Built while debugging "the whole world renders as air" on Knight Network
(see tools/research/README.md): it proved the wire data carried full 1.20.1
palettes, i.e. the loss was in menace's own Join Game handling, not in the
chunk decode.  It also doubles as a no-client NBT/palette reference: the
heightmap skipper below handles the named-entry form (every compound entry
is `tag + u16 name length + name + payload`), the usual place hand-rolled
NBT parsers go wrong.

Usage:
    python3 tools/knight_chunk_capture.py [dump.bin]

Needs `tools/research/knight_click_probe.py` on the import path (it reuses
its Conn/varint helpers) and credentials in the auth.txt layout documented
there.  The dump is written next to the script unless a path is given;
re-run the analysis offline with:
    python3 -c "import sys; sys.path.insert(0, 'tools'); \
        import knight_chunk_capture as cc; cc.analyze('chunk_dump.bin')"
"""
import os
import struct
import sys
import time

os.environ.setdefault("CONFIRM_MODE", "vonly")
os.environ.setdefault("KIT", "bare")
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "research"))
import click_probe as cp  # noqa: E402

DUMP_PATH = os.environ.get("MENACE_CHUNK_DUMP", "chunk_dump.bin")

raw_chunks = {}


def hook(data):
    # re-parse the packet body: x, z, NBT heightmaps, varint size, data
    off = 0
    cx = struct.unpack(">i", data[0:4])[0]
    cz = struct.unpack(">i", data[4:8])[0]
    # find the varint chunk-size after the heightmap NBT: scan a few candidate
    # offsets by trying to decode sections; simpler: store everything raw
    key = (cx, cz)
    if key not in raw_chunks and abs(cx) <= 2 and abs(cz) <= 2:
        raw_chunks[key] = data


def main():
    c = cp.Conn()
    c.on = {0x24: hook}
    # join manually (like cp.join but with our hook)
    hs = cp.varint(763) + cp.varint(len(cp.HOST)) + cp.HOST.encode() + struct.pack(">H", cp.PORT) + cp.varint(2)
    c.send(0x00, hs)
    c.send(0x00, cp.varint(len(cp.NAME)) + cp.NAME.encode() + b"\x00")
    t0 = time.time()
    while time.time() - t0 < 20:
        pid, data = c.recv()
        if pid == 0x03:
            c.threshold, _ = cp.read_varint(data, 0)
        elif pid == 0x02:
            break
        elif pid == 0x00:
            print("login disconnect:", data[:80].hex())
            return
    c.cmd(f"login {cp.PW}")
    dest = None
    t0 = time.time()
    clobi = (-37.7, 79.0, -65.5)
    while time.time() - t0 < 40:
        c.pump(0.5)
        if c.pos and abs(c.pos[0] - clobi[0]) + abs(c.pos[2] - clobi[2]) > 20:
            dest = c.pos
            break
        if c.events and ("DISCONNECT" in str(c.events) or "EOF" in c.events):
            print("died:", c.events[-1:])
            return
    print("landed lobi at", dest)
    # collect spawn-area chunks for 25 s
    t0 = time.time()
    while time.time() - t0 < 25:
        c.pump(0.5)
    print(f"captured {len(raw_chunks)} chunks:", sorted(raw_chunks)[:10])

    with open(DUMP_PATH, "wb") as f:
        for key, data in sorted(raw_chunks.items()):
            f.write(struct.pack(">iiI", key[0], key[1], len(data)))
            f.write(data)
    print("saved chunk_dump.bin")

    # offline: parse section palettes of chunk (0,0) area
    analyze()


def analyze(path=None):
    import collections
    with open(path or DUMP_PATH, "rb") as f:
        blob = f.read()
    off = 0
    while off < len(blob):
        cx, cz, ln = struct.unpack(">iiI", blob[off:off + 12])
        off += 12
        data = blob[off:off + ln]
        off += ln
        try:
            secs = parse_sections(data)
        except Exception as e:
            print(f"chunk {cx},{cz}: parse failed: {e}")
            continue
        ids = collections.Counter()
        counts = []
        for s in secs:
            counts.append(s["count"])
            ids.update(s["palette"])
        print(f"chunk {cx},{cz}: {len(secs)} sections, block_counts[:6]={counts[:6]}, "
              f"palette ids: {dict(list(ids.most_common(8)))}")


def parse_sections(data):
    """Parse the chunk data blob into section palettes (1.20.1 format)."""
    off = 0
    # skip x, z
    off += 8
    # skip heightmap NBT: decode_named/unnamed like menace
    off = skip_nbt(data, off)
    size, off = cp.read_varint(data, off)
    end = off + size
    sections = []
    while off < end and len(sections) < 24:
        block_count = struct.unpack(">h", data[off:off + 2])[0]; off += 2
        pal, off = read_container(data, off, 4096)
        _bio, off = read_container(data, off, 64)
        sections.append(dict(count=block_count, palette=pal))
    return sections


def skip_nbt(data, off):
    """Skip one NBT compound (named or unnamed)."""
    # sniff like menace: named-empty form starts 0x0a 0x00 0x00
    if data[off] == 0x0A and data[off + 1] == 0x00 and data[off + 2] == 0x00:
        off += 3  # tag + empty name
    else:
        off += 1  # unnamed: bare tag
    return skip_compound(data, off)


def skip_name(data, off):
    n = struct.unpack(">H", data[off:off + 2])[0]
    return off + 2 + n


def skip_compound(data, off):
    while True:
        tag = data[off]; off += 1
        if tag == 0:
            return off
        off = skip_name(data, off)          # every entry has a name!
        if tag == 1:
            off += 1
        elif tag == 2:
            off += 2
        elif tag in (3, 5):
            off += 4
        elif tag in (4, 6):
            off += 8
        elif tag == 7:
            n = struct.unpack(">i", data[off:off + 4])[0]; off += 4 + n
        elif tag == 8:
            n = struct.unpack(">H", data[off:off + 2])[0]; off += 2 + n
        elif tag == 9:
            et = data[off]; off += 1
            n = struct.unpack(">i", data[off:off + 4])[0]; off += 4
            off = skip_array(data, off, et, n)
        elif tag == 10:
            off = skip_compound(data, off)
        elif tag == 11:
            n = struct.unpack(">i", data[off:off + 4])[0]; off += 4 + 4 * n
        elif tag == 12:
            n = struct.unpack(">i", data[off:off + 4])[0]; off += 4 + 8 * n
        else:
            raise ValueError(f"bad tag {tag} at {off - 1}")


def skip_array(data, off, et, n):
    # for simplicity only handle compounds/lists of compounds/ints
    if et == 10:
        for _ in range(n):
            off = skip_compound(data, off)
    else:
        sizes = {1: 1, 2: 2, 3: 4, 4: 8, 5: 4, 6: 8}
        off += sizes.get(et, 0) * n
    return off


def read_container(data, off, entries):
    bits = data[off]; off += 1
    if bits == 0:
        v, off = cp.read_varint(data, off)
        _dl, off = cp.read_varint(data, off)
        return [v], off
    if bits > 32:
        raise ValueError(f"bits {bits}")
    palette = []
    if bits <= 8:
        n, off = cp.read_varint(data, off)
        for _ in range(n):
            v, off = cp.read_varint(data, off)
            palette.append(v)
    lc, off = cp.read_varint(data, off)
    epl = 64 // bits
    mask = (1 << bits) - 1
    vals = []
    for _ in range(lc):
        word = struct.unpack(">Q", data[off:off + 8])[0]; off += 8
        for j in range(epl):
            vals.append((word >> (j * bits)) & mask)
    if palette:
        return [palette[i] for i in vals[:entries]], off
    return vals[:entries], off


if __name__ == "__main__":
    main()
