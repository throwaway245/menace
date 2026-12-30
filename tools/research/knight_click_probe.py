#!/usr/bin/env python3
"""Raw-byte probe: join Knight (offline mode), open the auto-login GUI,
send one CONTAINER_CLICK variant, and record how the server reacts.

The goal is to find the click packet encoding that ViaVersion
(1.20.1 -> 1.21.11 behind the scenes) translates without kicking us.
"""
import os
import socket
import struct
import sys
import time
import zlib

TRACE = "--trace" in sys.argv
PW = open("/home/user/knight/auth.txt").read().split("password=")[1].strip()
NAME = open("/home/user/knight/auth.txt").read().split("username=")[1].split("\n")[0]
HOST, PORT = "play.knightnw.com", 25565


def varint(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def read_varint(data, off):
    v, sh = 0, 0
    while True:
        b = data[off]
        off += 1
        v |= (b & 0x7F) << sh
        if not b & 0x80:
            return v, off
        sh += 7


def rstr(data, off):
    ln, off = read_varint(data, off)
    return data[off : off + ln], off + ln


def slot_bytes(present, item_id=0, count=0):
    if present:
        return bytes([1]) + varint(item_id) + struct.pack(">b", count) + b"\x00"
    return b"\x00"


class Conn:
    def __init__(self):
        self.s = socket.create_connection((HOST, PORT), timeout=15)
        self.buf = b""
        self.threshold = None
        self.events = []
        self.stateid = {}   # window -> latest stateid
        self.slot_count = {}
        self.on = {}        # optional pid -> callback(data)
        self.pos = None

    def send(self, pid, payload):
        body = varint(pid) + payload
        if self.threshold is not None:
            uncomp = varint(len(body)) if len(body) >= self.threshold else varint(0)
            data = uncomp + (zlib.compress(body) if len(body) >= self.threshold else body)
        else:
            data = body
        self.s.sendall(varint(len(data)) + data)

    def _read_exact(self, n):
        while len(self.buf) < n:
            chunk = self.s.recv(65536)
            if not chunk:
                raise ConnectionError("eof")
            self.buf += chunk
        out, self.buf = self.buf[:n], self.buf[n:]
        return out

    def recv(self):
        ln, sh = 0, 0
        while True:
            b = self._read_exact(1)
            ln |= (b[0] & 0x7F) << sh
            if not b[0] & 0x80:
                break
            sh += 7
        data = self._read_exact(ln)
        if self.threshold is not None:
            u, off = read_varint(data, 0)
            data = zlib.decompress(data[off:]) if u != 0 else data[off:]
        pid, off = read_varint(data, 0)
        return pid, data[off:]

    def chat(self, msg):
        # 1.20.1: string, ts i64, salt i64, optional sig, offset varint, ack bitset (3 bytes)
        now = int(time.time() * 1000)
        self.send(0x05, varint(len(msg.encode())) + msg.encode()
                  + struct.pack(">q", now) + struct.pack(">q", 0)
                  + b"\x00" + varint(0) + b"\x00\x00\x00")

    def tab(self, text, txid=42):
        # 1.20.1: varint id, string text, bool assumeCommand, bool hasPosition, varint blockpos
        t = text.encode()
        self.send(0x09, varint(txid) + varint(len(t)) + t)

    def cmd(self, cmdline):
        # 1.20.1 chat_command: no slash, ts, salt, empty arg sigs, messageCount, ack
        now = int(time.time() * 1000)
        c = cmdline.encode()
        self.send(0x04, varint(len(c)) + c + struct.pack(">q", now) + struct.pack(">q", 0)
                  + varint(0) + varint(0) + b"\x00\x00\x00")

    def pump(self, seconds):
        end = time.time() + seconds
        self.s.settimeout(0.5)
        got = []
        while time.time() < end:
            try:
                pid, data = self.recv()
            except (socket.timeout, TimeoutError):
                continue
            except ConnectionError:
                self.events.append("EOF")
                return got
            got.append((pid, data))
            if pid in self.on:
                try:
                    self.on[pid](data)
                except Exception:
                    pass
            if TRACE:
                print(f"    < 0x{pid:02X} {len(data)}B {data[:16].hex()}")
            if pid == 0x23:  # keep alive
                v, _ = struct.unpack(">q", data[:8])[0], 0
                self.send(0x12, data[:8])
            elif pid == 0x3C:  # synchronize position
                # x(8) y(8) z(8) yaw(4) pitch(4) = 32 bytes, THEN flags u8, then varint id
                try:
                    x, y, z = struct.unpack(">ddd", data[:24])
                    print(f"  [pos] x={x:.1f} y={y:.1f} z={z:.1f}")
                except Exception:
                    pass
                flags = data[32]
                tid, o = read_varint(data, 33)
                mode = os.environ.get("CONFIRM_MODE", "vbool")
                pay = varint(tid) + (b"" if mode == "vonly" else bytes([flags & 1]))
                self.send(0x00, pay)
            elif pid == 0x32:  # ping
                i, = struct.unpack(">i", data[:4])
                self.send(0x20, struct.pack(">i", i))
            elif pid == 0x1A:  # disconnect (play)
                try:
                    msg, _ = rstr(data, 0)
                    reason = msg.decode("utf-8", errors="replace")
                except Exception:
                    reason = data.hex()
                self.events.append("DISCONNECT: " + reason[:2000])
                print("  [DISCONNECT] " + reason[:2000])
                return got
            elif pid == 0x12:  # set container content
                w = data[0]
                sid, o = read_varint(data, 1)
                cnt, o = read_varint(data, o)
                self.stateid[w] = sid
                self.slot_count[w] = cnt
                self.events.append(f"CONTENT(w{w},s{sid},n{cnt})")
                if w != 0:
                    items = []
                    for i in range(cnt):
                        pres = data[o]; o += 1
                        if pres:
                            iid, o = read_varint(data, o)
                            icnt = struct.unpack(">b", data[o:o+1])[0]; o += 1
                            if data[o] == 0:
                                o += 1
                                items.append(f"{i}:id{iid}x{icnt}")
                            else:
                                items.append(f"{i}:id{iid}x{icnt}+nbt")
                        else:
                            items.append(f"{i}:-")
                    print(f"  [gui] w{w} items: {' | '.join(items[:30])}")
            elif pid == 0x14:  # set container slot
                w = data[0]
                sid, o = read_varint(data, 1)
                self.stateid[w] = sid
                self.events.append(f"SLOT(w{w},s{sid})")
            elif pid == 0x11:  # close container
                self.events.append("CLOSE")
            elif pid == 0x0F:  # tab complete
                try:
                    tid, o = read_varint(data, 0)
                    start, o = read_varint(data, o)
                    length, o = read_varint(data, o)
                    cnt, o = read_varint(data, o)
                    matches = []
                    for _ in range(min(cnt, 40)):
                        m, o = rstr(data, o)
                        has_tip = data[o]; o += 1
                        if has_tip:
                            tip, o = rstr(data, o)
                        matches.append(m.decode("utf-8", "replace"))
                    print(f"  [tab] id={tid} start={start} len={length} matches: {matches}")
                except Exception as e:
                    print(f"  [tab?] {data[:80].hex()} ({e})")
            elif pid == 0x64:  # system chat
                try:
                    msg, _ = rstr(data, 0)
                    print("  [chat] " + msg.decode("utf-8", "replace")[:700])
                except Exception:
                    print("  [chat?] " + data[:60].hex())
            elif pid == 0x46:  # action bar
                try:
                    msg, _ = rstr(data, 0)
                    t = msg.decode("utf-8", "replace")
                    if len(t) > 4:
                        print("  [bar] " + t[:400])
                except Exception:
                    pass
            elif pid in (0x5D, 0x5F):  # titles
                try:
                    msg, _ = rstr(data, 0)
                    t = msg.decode("utf-8", "replace")
                    if len(t) > 4:
                        print("  [title] " + t[:300])
                except Exception:
                    pass
            elif pid == 0x35:  # player chat
                try:
                    msg, o = rstr(data, 0)
                    print("  [pchat] " + msg.decode("utf-8", "replace")[:220])
                except Exception:
                    pass
        return got


def join():
    c = Conn()
    hs = varint(763) + varint(len(HOST)) + HOST.encode() + struct.pack(">H", PORT) + varint(2)
    body = varint(0) + hs
    c.send(0x00, hs)
    c.send(0x00, varint(len(NAME)) + NAME.encode() + b"\x00")  # login start, no uuid
    # login phase: set compression (0x03), login success (0x02), disconnect(0x00)
    t0 = time.time()
    while time.time() - t0 < 20:
        try:
            pid, data = c.recv()
        except (ConnectionError, socket.timeout, TimeoutError) as e:
            print(f"  login-phase error: {e!r}")
            raise
        if TRACE:
            print(f"  login < 0x{pid:02X} {len(data)}B {data[:24].hex()}")
        if pid == 0x03:
            c.threshold, _ = read_varint(data, 0)
        elif pid == 0x02:
            break
        elif pid == 0x00:
            raise SystemExit(f"login disconnect pid-frame: {data[:120].hex()}")
    # configurable post-join kit: KIT env = comma list of brand,settings,held (default all)
    kit = (os.environ.get("KIT") or "brand,settings,held").split(",")
    if "brand" in kit:
        brand = varint(len("minecraft:brand")) + b"minecraft:brand" + b"\x00"
        c.send(0x0D, brand)
    if "settings" in kit:
        # locale, viewDistance u8, chatMode varint, chatColors, skinParts u8, mainHand varint,
        # enableTextFiltering, allowServerListings  (8 fields in 1.20.1)
        settings = varint(5) + b"en_US" + b"\x08" + varint(0) + b"\x01" + b"\x7f" + varint(1) + b"\x00" + b"\x01"
        c.send(0x08, settings)
    if "held" in kit:
        c.send(0x28, varint(0))  # 763 held_item_slot = 0x28
    # play phase: wait for the auth GUI content (window 1)
    win, stateid, n_slots = None, None, None
    t0 = time.time()
    while time.time() - t0 < 25:
        for pid, data in c.pump(1.0):
            if pid == 0x12:  # set container content
                w = data[0]
                sid, o = read_varint(data, 1)
                cnt, o = read_varint(data, o)
                print(f"  [gui] content window {w} stateid {sid} slots {cnt}")
                if w != 0:
                    win, stateid, n_slots = w, sid, cnt
            elif pid == 0x14:  # set container slot
                w = data[0]
                sid, o = read_varint(data, 1)
                print(f"  [gui] slot update window {w} stateid {sid}")
                if w != 0 and win is None:
                    win, stateid = w, sid
            elif pid == 0x2E:  # open screen
                print("  [gui] OpenScreen arrived")
        if win is not None:
            break
        if c.events:
            break
    return c, win, stateid, n_slots


def variant_packet(v, win, stateid, slot):
    win = win if win is not None else 1
    stateid = stateid if stateid is not None else 0
    if v == "V1":  # spec format, empty prediction, empty cursor
        return varint(win) + varint(stateid) + struct.pack(">h", slot) + bytes([0]) + varint(0) + b"\x00"
    if v == "V2":  # prediction says the slot became EMPTY (present=false)
        return (
            varint(win) + varint(stateid) + struct.pack(">h", slot)
            + bytes([0]) + varint(1)
            + struct.pack(">h", slot) + b"\x00" + b"\x00"
        )
    if v == "V3":  # prediction present=true with a generic item
        return (
            varint(win) + varint(stateid) + struct.pack(">h", slot)
            + bytes([0]) + varint(1)
            + struct.pack(">h", slot) + slot_bytes(True, 1, 1) + b"\x00"
        )
    if v == "V4":  # cursor item present
        return (
            varint(win) + varint(stateid) + struct.pack(">h", slot)
            + bytes([0]) + varint(0) + slot_bytes(True, 1, 1)
        )
    if v == "V5":  # no container id (menace's old bug) — control
        return varint(stateid) + struct.pack(">h", slot) + bytes([0]) + varint(0) + b"\x00"
    if v == "V6":  # right-click button
        return varint(win) + varint(stateid) + struct.pack(">h", slot) + bytes([1]) + varint(0) + b"\x00"
    if v == "V7":  # shift-click (mode 1)
        return varint(win) + varint(stateid) + struct.pack(">h", slot) + bytes([0]) + varint(1) + b"\x00"
    if v == "V8":  # stateId=0 "no state" special case
        return varint(win) + varint(0) + struct.pack(">h", slot) + bytes([0]) + varint(0) + b"\x00"
    if v == "V9":  # mode=0 but changed entry carries a real-looking item (id 816 = lobby item)
        return (
            varint(win) + varint(stateid) + struct.pack(">h", slot)
            + bytes([0]) + varint(1)
            + struct.pack(">h", slot) + slot_bytes(True, 816, 1) + b"\x00"
        )
    raise ValueError(v)


def main():
    seq = os.environ.get("SEQ", "")  # "chat:/login PW" | "click:W:S:V" | "wait:5"
    print(f"=== seq={seq or '(control)'}")
    try:
        c, win, stateid, n_slots = join()
    except (SystemExit, ConnectionError) as e:
        print("  join failed:", e)
        return
    dead = False
    for step in [s for s in seq.split(",") if s]:
        parts = step.split(":")
        c.events = []
        if parts[0] == "chat":
            msg = step[len("chat:"):]
            print(f"  -> chat: {msg}")
            c.chat(msg)
        elif parts[0] == "cmd":
            m = step[len("cmd:"):]
            print(f"  -> cmd: {m}")
            c.cmd(m)
        elif parts[0] == "tab":
            t = step[len("tab:"):]
            print(f"  -> tab: {t}")
            c.tab(t)
        elif parts[0] == "wait":
            c.pump(int(parts[1]))
            print(f"  (wait) events: {c.events or ['none']}")
            continue
        elif parts[0] == "click":
            _, w, s, v = parts
            w, s = int(w), int(s)
            sid = c.stateid.get(w, 0)
            print(f"  -> click window {w} slot {s} variant {v} stateid {sid}")
            c.send(0x0B, variant_packet(v, w, sid, s))
        c.pump(6)
        evs = c.events
        print(f"  events: {evs or ['none']}")
        if any("DISCONNECT" in x or x == "EOF" for x in evs):
            print("  >> DEAD after this step")
            dead = True
            break
    if not dead:
        try:
            c.pump(5)
        except OSError:
            pass
        print(f"  final events: {c.events or ['none']}")
    try:
        c.s.close()
    except Exception:
        pass


if __name__ == "__main__":
    main()
