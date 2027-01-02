#!/usr/bin/env python3
"""A fake Menace gateway for offline browser smoke tests.

Serves the `web/` page and its assets, accepts the `/ws` WebSocket, and feeds
the browser a small hand-made world (hills, water pool, tree, torches,
glowstone, glass box) plus periodic player state and two entities.  No
Minecraft server needed, so the renderer can be exercised end to end.

Usage:  python3 tools/e2e/fake_gateway.py [port]     (default 8080)
"""

import json
import math
import struct
import sys
import threading
import time
import base64
import hashlib
import socket
import os
from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler

WEB_ROOT = os.path.join(os.path.dirname(__file__), "..", "..", "web")

# ---------------------------------------------------------------- block table
NAMES = [
    "air", "grass_block", "dirt", "stone", "oak_log", "oak_leaves", "glass",
    "water", "torch", "glowstone", "sand",
]
# state id -> (shape, flags, props); ids are their index in this list
STATES = [
    (0, 0, 0),           # 0 air
    (1, 1 | 2, 0),       # 1 grass_block  CUBE OPAQUE|SOLID
    (1, 1 | 2, 0),       # 2 dirt
    (1, 1 | 2, 0),       # 3 stone
    (1, 1 | 2, 16),      # 4 oak_log — props bits 4-5 = axis: 1 = vertical (y)
    (1, 4, 0),           # 5 oak_leaves   CUBE CUTOUT
    (1, 4 | 2, 0),       # 6 glass        CUBE CUTOUT|SOLID
    (5, 8, 0),           # 7 water        LIQUID WATER
    (4, 4, 0),           # 8 torch        CROSS CUTOUT
    (1, 1 | 2, 0),       # 9 glowstone
    (1, 1 | 2, 0),       # 10 sand
]
AIR, GRASS, DIRT, STONE, LOG, LEAVES, GLASS, WATER, TORCH, GLOW, SAND = range(11)


def block_table() -> bytes:
    out = bytearray([0x10])
    out += struct.pack("<H", len(NAMES))
    for n in NAMES:
        b = n.encode()
        out += struct.pack("<H", len(b)) + b
    out += struct.pack("<I", len(STATES))
    for i, (shape, flags, props) in enumerate(STATES):
        # state id i uses name i — NAMES and STATES are parallel on purpose
        out += struct.pack("<HBBH", i, shape, flags, props)
    for n in NAMES:  # RGBA fallback colour per name
        out += bytes([120, 96, 72, 255])
    return bytes(out)


# ------------------------------------------------------------------ world gen
SIZE = 96  # x,z in [0, SIZE) — 6x6 chunks
SEA = 62


def height(x: int, z: int) -> int:
    # periodic so any world size tiles seamlessly
    px = x % 24
    pz = z % 24
    h = 64 + int(2.0 * math.sin(px / 9.0) + 1.5 * math.cos(pz / 7.0))
    if 18 <= px < 25 and 16 <= pz < 23:  # pond basin
        return 61
    return max(52, min(76, h))


def is_pool(x: int, z: int) -> bool:
    px, pz = x % 24, z % 24
    return 19 <= px < 24 and 17 <= pz < 22


def section_sy_bounds():
    return 3, 4  # y 48..79


def section_blocks(sy: int, cx: int, cz: int):
    """Blocks for one section as {index: state} with index ((y&15)*16+z)*16+x."""
    fills = {}
    y0 = sy * 16
    # features (tree, torches, glass) only in the 0,0 tile of the pattern
    tile_x, tile_z = cx % 4, cz % 4
    # only this chunk's 16x16 slice — the section index is chunk-local
    for z in range(cz * 16, cz * 16 + 16):
        for x in range(cx * 16, cx * 16 + 16):
            h = height(x, z)
            for y in range(max(y0, 48), min(y0 + 16, 80)):
                s = AIR
                if is_pool(x, z):
                    if y <= 58:
                        s = STONE
                    elif y <= 61:
                        s = DIRT
                    elif y <= SEA:
                        s = WATER
                    elif y == SEA + 1 and (x in (19, 23) or z in (17, 21)):
                        s = SAND  # beach ring top layer
                else:
                    if y <= h - 4:
                        s = STONE
                    elif y < h:
                        s = DIRT
                    elif y == h:
                        s = GRASS
                if s:
                    fills[((y - y0) * 16 + (z & 15)) * 16 + (x & 15)] = s
    if sy == 4 and tile_x == 0 and tile_z == 0:  # features live above the ground (y 64..79)
        def put(x, y, z, s):
            if y0 <= y < y0 + 16 and x >> 4 == cx and z >> 4 == cz:
                fills[((y - y0) * 16 + (z & 15)) * 16 + (x & 15)] = s
        # oak tree at (10,10), ground height there
        th = height(10, 10)
        for dy in range(1, 5):
            put(10, th + dy, 10, LOG)
        for dx in range(-2, 3):
            for dz in range(-2, 3):
                for dy in range(3, 6):
                    if abs(dx) + abs(dz) + (dy - 4) <= 3 and not (dx == 0 and dz == 0 and dy < 4):
                        put(10 + dx, th + dy, 10 + dz, LEAVES)
        # torches scattered on the ground
        for (tx, tz) in [(6, 5), (14, 20), (30, 30), (2, 40), (36, 12), (50, 44)]:
            put(tx, height(tx, tz) + 1, tz, TORCH)
        # glowstone lamp — tests block light + warm tint
        put(16, height(16, 4) + 1, 4, GLOW)
        # glass box — tests cutout face culling
        gh = height(24, 8)
        for dx in range(3):
            for dz in range(3):
                for dy in range(3):
                    edge = dx in (0, 2) or dz in (0, 2) or dy in (0, 2)
                    if edge:
                        put(23 + dx, gh + 1 + dy, 7 + dz, GLASS)
    return fills


def encode_section(sy: int, cx: int, cz: int) -> bytes:
    fills = section_blocks(sy, cx, cz)
    used = sorted(set(fills.values()) | {AIR})
    pal_idx = {s: i for i, s in enumerate(used)}
    bits = 4 if len(used) <= 16 else 8
    per_word = 32 // bits
    words = []
    for w0 in range(0, 4096, per_word):
        word = 0
        for j in range(per_word):
            i = w0 + j
            if i < 4096:
                s = fills.get(i, AIR)
                word |= pal_idx[s] << (j * bits)
        words.append(word)
    out = bytearray(struct.pack("<bH", sy, len(used)))
    for s in used:
        out += struct.pack("<H", s)
    out += struct.pack("<B", bits)
    out += struct.pack("<H", len(words))
    for w in words:
        out += struct.pack("<I", w & 0xFFFFFFFF)
    return bytes(out)


def chunk_message(cx: int, cz: int) -> bytes:
    lo, hi = section_sy_bounds()
    out = bytearray([0x01])
    out += struct.pack("<iiB", cx, cz, hi - lo + 1)
    for sy in range(lo, hi + 1):
        out += encode_section(sy, cx, cz)
    return bytes(out)


# ------------------------------------------------------------------- messages
def hello() -> str:
    return json.dumps({
        "t": "hello", "server": "fake-gateway", "username": "Tester",
        "min_y": -64, "height": 384,
    })


def state_json(t: float) -> str:
    px, pz = 8.5, 8.5
    py = height(8, 8) + 1.0  # stand on the grass, not inside the hill
    yaw = -35.0 + 12.0 * math.sin(t / 9.0)
    entities = [
        {"id": 100, "kind": "minecraft:zombie", "pos": [12.5, height(12, 11) + 1.0, 11.5],
         "yaw": 120.0, "pitch": 0.0, "health": 20.0},
        {"id": 101, "kind": "minecraft:pig", "pos": [5.5, height(5, 14) + 1.0, 14.5],
         "yaw": 210.0, "pitch": 0.0, "health": 10.0},
    ]
    # real 1.20.1 registry ids (the browser resolves them via items.json):
    # grass_block=14, torch=269, oak_log=110, glass=166, flint_and_steel=758
    hotbar = [
        {"id": 14, "count": 64}, {"id": 269, "count": 16},
        {"id": 110, "count": 32}, {"id": 166, "count": 12},
        {"id": 0, "count": 0}, {"id": 0, "count": 0}, {"id": 0, "count": 0},
        {"id": 0, "count": 0}, {"id": 0, "count": 0},
    ]
    # full window-0 inventory the way the real gateway sends it:
    # slot 0 = crafting result, 1-4 grid, 5-8 armor, 9-35 main, 36-44 hotbar,
    # 45 off-hand.  Second hotbar slot holds a non-block item so the UI and
    # the held-item rendering can be exercised offline.
    inventory = [{"id": 0, "count": 0} for _ in range(46)]
    for i, stack in enumerate(hotbar):
        inventory[36 + i] = stack
    inventory[10] = {"id": 758, "count": 1}   # flint_and_steel in the main grid
    cursor_stack = {"id": 0, "count": 0}
    return json.dumps({
        "t": "state", "tick": int(t * 20), "ping": 12, "connected": True,
        "player": {
            "pos": [px, py, pz], "eye": [px, py + 1.62, pz],
            "yaw": yaw, "pitch": 8.0, "on_ground": True, "health": 20.0,
            "food": 20, "gamemode": 1, "flying": False, "sneaking": False,
            "sprinting": False, "entity_id": 1, "held_slot": 0,
            "view_distance": 8, "dimension": "minecraft:overworld",
            "time": 6000, "world_age": 3, "digging": None,
            "task": "", "task_detail": "", "notice": "", "notice_seq": 0,
            "hotbar": hotbar,
            "inventory": inventory,
            "cursor": cursor_stack,
        },
        "entities": entities,
        "players": [],
    })


# ------------------------------------------------------------ websocket plumbing
class FakeGatewayHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "FakeGateway/1"

    def log_message(self, fmt, *args):
        pass

    def do_GET(self):
        if self.headers.get("Upgrade", "").lower() == "websocket":
            self.handle_websocket()
            return
        path = self.path.split("?")[0]
        if path == "/":
            path = "/index.html"
        fs_path = os.path.normpath(os.path.join(WEB_ROOT, path.lstrip("/")))
        if not fs_path.startswith(os.path.abspath(WEB_ROOT)) or not os.path.isfile(fs_path):
            self.send_error(404)
            return
        ctype = {
            ".html": "text/html", ".js": "text/javascript",
            ".css": "text/css", ".json": "application/json",
            ".png": "image/png",
        }.get(os.path.splitext(fs_path)[1], "application/octet-stream")
        with open(fs_path, "rb") as f:
            body = f.read()
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    # -- websocket ----------------------------------------------------------
    def handle_websocket(self):
        key = self.headers.get("Sec-WebSocket-Key", "")
        accept = base64.b64encode(
            hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()
        ).decode()
        self.send_response(101, "Switching Protocols")
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", accept)
        self.end_headers()
        self.close_connection = True  # we own the raw socket from here on
        conn = self.connection
        pusher = threading.Thread(target=self.push_world, daemon=True)
        pusher.start()
        # drain client frames (orders, pings) until the socket closes
        try:
            while True:
                fin_op = conn.recv(2)
                if len(fin_op) < 2:
                    break
                opcode = fin_op[0] & 0x0F
                masked = fin_op[0] & 0x80
                length = fin_op[1] & 0x7F
                if length == 126:
                    length = struct.unpack(">H", conn.recv(2))[0]
                elif length == 127:
                    length = struct.unpack(">Q", conn.recv(8))[0]
                mask = conn.recv(4) if masked else b"\0\0\0\0"
                payload = bytearray()
                while len(payload) < length:
                    chunk = conn.recv(length - len(payload))
                    if not chunk:
                        raise ConnectionError
                    payload += chunk
                if masked:
                    payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
                if opcode == 0x8:  # close
                    break
                if opcode == 0x9:  # ping -> pong
                    self.ws_send(payload, 0xA)
        except (ConnectionError, OSError):
            pass

    def ws_send(self, payload: bytes, opcode: int = 0x1):
        header = bytearray([0x80 | opcode])
        n = len(payload)
        if n < 126:
            header.append(n)
        elif n < 65536:
            header.append(126)
            header += struct.pack(">H", n)
        else:
            header.append(127)
            header += struct.pack(">Q", n)
        self.connection.sendall(bytes(header) + payload)

    def push_world(self):
        time.sleep(0.2)
        try:
            self.ws_send(hello().encode())
            self.ws_send(block_table(), 0x2)
            for cx in range(-3, 3):
                for cz in range(-3, 3):
                    self.ws_send(chunk_message(cx, cz), 0x2)
            t0 = time.time()
            # stream state for a few seconds, then stop so browser tests can
            # drive time/position themselves without being overwritten
            for i in range(20):
                self.ws_send(state_json(time.time() - t0).encode())
                time.sleep(0.2)
            while True:
                time.sleep(1)
        except (ConnectionError, OSError):
            pass


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8080
    server = ThreadingHTTPServer(("0.0.0.0", port), FakeGatewayHandler)
    print(f"fake gateway on http://0.0.0.0:{port} serving {os.path.abspath(WEB_ROOT)}")
    server.serve_forever()


if __name__ == "__main__":
    main()
