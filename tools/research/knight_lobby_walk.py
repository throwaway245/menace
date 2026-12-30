#!/usr/bin/env python3
"""Join Knight, /login, land in the main lobby (lobi), walk around,
capture heightmap chunks + visible players, then leave.
Writes lobby_capture.json for the renderer + prints a player table."""
import json
import math
import os
import struct
import sys
import time

os.environ.setdefault("CONFIRM_MODE", "vonly")
os.environ.setdefault("KIT", "brand,settings")
sys.path.insert(0, "/home/user/knight")
import click_probe as cp  # noqa: E402

CLOBI = (-37.7, 79.0, -65.5)
PLAYER_TYPE = 122
PW = cp.PW


def read_varint(data, off):
    v, sh = 0, 0
    while True:
        b = data[off]; off += 1
        v |= (b & 0x7F) << sh
        if not b & 0x80:
            return v, off
        sh += 7


def unpack_heightmap(longs):
    out = []
    for L in longs:
        L &= (1 << 64) - 1
        for j in range(7):          # 7 x 9-bit entries per long, unused bits skipped
            out.append((L >> (j * 9)) & 0x1FF)
            if len(out) == 256:
                return out
    return out


def read_nbt(buf, off):
    """Minimal NBT reader; returns (python value, next offset)."""
    def hdr(o):
        t = buf[o]; o += 1
        ln = struct.unpack(">H", buf[o:o + 2])[0]; o += 2
        return t, buf[o:o + ln].decode("utf-8", "replace"), o + ln

    def pay(t, o):
        if t == 1: return buf[o], o + 1
        if t == 2: return struct.unpack(">h", buf[o:o + 2])[0], o + 2
        if t == 3: return struct.unpack(">i", buf[o:o + 4])[0], o + 4
        if t == 4: return struct.unpack(">q", buf[o:o + 8])[0], o + 8
        if t == 5: return struct.unpack(">f", buf[o:o + 4])[0], o + 4
        if t == 6: return struct.unpack(">d", buf[o:o + 8])[0], o + 8
        if t == 7:
            n = struct.unpack(">i", buf[o:o + 4])[0]; return buf[o + 4:o + 4 + n], o + 4 + n
        if t == 8:
            ln = struct.unpack(">H", buf[o:o + 2])[0]; return buf[o + 2:o + 2 + ln], o + 2 + ln
        if t == 9:
            et = buf[o]; o += 1
            n = struct.unpack(">i", buf[o:o + 4])[0]; o += 4
            vals = []
            for _ in range(n):
                v, o = pay(et, o); vals.append(v)
            return vals, o
        if t == 10:
            out = {}
            while True:
                t2, n2, o2 = hdr(o)
                if t2 == 0:
                    return out, o2
                v, o = pay(t2, o2)
                out[n2] = v
        if t == 11:
            n = struct.unpack(">i", buf[o:o + 4])[0]; o += 4
            return list(struct.unpack(f">{n}i", buf[o:o + 4 * n])), o + 4 * n
        if t == 12:
            n = struct.unpack(">i", buf[o:o + 4])[0]; o += 4
            return list(struct.unpack(f">{n}q", buf[o:o + 8 * n])), o + 8 * n
        raise ValueError(f"nbt tag {t}")

    t, name, off = hdr(off)
    return pay(t, off)


class WalkConn(cp.Conn):
    def __init__(self):
        super().__init__()
        self.heights = {}    # (cx,cz) -> [256]
        self.entities = {}   # eid -> {uuid,x,y,z,name}
        self.names = {}      # uuid hex -> name
        self.path = []
        self.spawn_counts = {}
        self.on = {
            0x24: self._chunk,
            0x01: self._spawn,
            0x3A: self._pinfo,
            0x68: self._tele,
            0x3C: self._sync,
        }

    def _chunk(self, data):
        cx = struct.unpack(">i", data[0:4])[0]
        cz = struct.unpack(">i", data[4:8])[0]
        hm, _ = read_nbt(data, 8)
        for key in ("MOTION_BLOCKING", "WORLD_SURFACE", "OCEAN_FLOOR"):
            longs = hm.get(key)
            if isinstance(longs, list) and longs:
                self.heights[(cx, cz)] = unpack_heightmap(longs)
                return

    def _spawn(self, data):
        o = 0
        eid, o = read_varint(data, o)
        uuid = data[o:o + 16].hex(); o += 16
        etype, o = read_varint(data, o)
        self.spawn_counts[etype] = self.spawn_counts.get(etype, 0) + 1
        if etype != PLAYER_TYPE:
            return
        x, y, z = struct.unpack(">ddd", data[o:o + 24])
        nm = self.names.get(uuid, "?")
        self.entities[eid] = dict(uuid=uuid, x=x, y=y, z=z, name=nm)
        print(f"  [player] {nm} spawned at {x:.0f},{y:.0f},{z:.0f}")

    def _tele(self, data):
        o = 0
        eid, o = read_varint(data, o)
        if eid in self.entities:
            x, y, z = struct.unpack(">ddd", data[o:o + 24])
            e = self.entities[eid]
            e.update(x=x, y=y, z=z)

    def _sync(self, data):
        try:
            x, y, z = struct.unpack(">ddd", data[:24])
            self.pos = (x, y, z)
        except Exception:
            pass

    def _pinfo(self, data):
        o = 0
        flags = data[o]; o += 1
        cnt, o = read_varint(data, o)
        for _ in range(cnt):
            uuid = data[o:o + 16].hex(); o += 16
            if flags & 0x01:  # add_player: name + props
                ln = struct.unpack(">H", data[o:o + 2])[0]; o += 2
                name = data[o:o + ln].decode("utf-8", "replace"); o += ln
                self.names[uuid] = name
                pc, o = read_varint(data, o)
                for _p in range(pc):
                    ln = struct.unpack(">H", data[o:o + 2])[0]; o += 2 + ln
                    ln = struct.unpack(">H", data[o:o + 2])[0]; o += 2 + ln
                    has_sig = data[o]; o += 1
                    if has_sig:
                        ln = struct.unpack(">H", data[o:o + 2])[0]
                        o += 2 + ln
            if flags & 0x02:  # initialize_chat
                has = data[o]; o += 1
                if has:
                    o += 16 + 8  # uuid + expiry
                    for _k in range(2):
                        ln, o = read_varint(data, o)
                        o += ln
            if flags & 0x04:  # gamemode
                _, o = read_varint(data, o)
            if flags & 0x08:  # listed
                o += 1
            if flags & 0x10:  # latency
                _, o = read_varint(data, o)
            if flags & 0x20:  # display name (optional chat)
                has = data[o]; o += 1
                if has:
                    ln = struct.unpack(">H", data[o:o + 2])[0]
                    o += 2 + ln


def ground_y(c, x, z):
    cx, cz = math.floor(x) >> 4, math.floor(z) >> 4
    arr = c.heights.get((cx, cz))
    if not arr:
        return None
    col = (math.floor(x) & 15) + (math.floor(z) & 15) * 16
    h = arr[col]
    if h <= 0 or h > 200:
        return None
    return float(h)


def main():
    cp.Conn = WalkConn  # make join() build our capturing connection
    print("=== join")
    c, _w, _s, _n = cp.join()
    print("=== login")
    c.cmd(f"login {PW}")
    dest = None
    t0 = time.time()
    while time.time() - t0 < 30:
        c.pump(0.5)
        if c.pos and math.dist(c.pos, CLOBI) > 40:
            dest = c.pos
            break
        if c.events and ("DISCONNECT" in str(c.events) or "EOF" in c.events):
            print("  died during transfer:", c.events)
            return
    if not dest:
        print("  never left clobi; pos:", c.pos, "events:", c.events)
        return
    print(f"=== landed lobi at {dest}; clearing clobi data")
    c.heights.clear()
    c.entities.clear()
    # settle & collect chunks
    t0 = time.time()
    stable = 0
    while time.time() - t0 < 18:
        c.pump(0.5)
        n = len(c.heights)
        if time.time() - t0 > 6 and n == stable and n >= 30:
            break
        stable = n
    top = sorted(c.spawn_counts.items(), key=lambda kv: -kv[1])[:12]
    print(f"=== {len(c.heights)} chunks captured, {len(c.entities)} player entities, "
          f"{len(c.names)} tab names; spawn types: {top}")

    # walk: square ring around spawn, ground-glued via heightmaps
    ring = [(20, 0), (30, 10), (30, 30), (0, 30), (-30, 30), (-40, 0), (-30, -30),
            (0, -30), (20, -20), (10, -10), (0, 0)]
    wp = []
    bx, bz = c.pos[0], c.pos[2]
    px, pz = 0.0, 0.0
    for dx, dz in ring:
        wx, wz = bx + dx, bz + dz
        steps = max(1, int(max(abs(wx - px), abs(wz - pz))))
        for i in range(1, steps + 1):
            wp.append((px + (wx - px) * i / steps, pz + (wz - pz) * i / steps))
        px, pz = wx, wz
    y = c.pos[1]
    base_y = y
    yaw = 0.0
    walked = 0
    for i, (wx, wz) in enumerate(wp):
        if c.events and ("DISCONNECT" in str(c.events) or "EOF" in c.events):
            print("  died while walking:", c.events[-1:])
            break
        yaw = (yaw + 25.0) % 360.0
        gy = ground_y(c, wx, wz)
        if gy is not None and base_y - 25 <= gy <= base_y + 4:
            y = gy
        try:
            c.send(0x15, struct.pack(">dddff", wx, y, wz, yaw, 0.0) + b"\x01")
        except Exception:
            print("  send failed; abort walk")
            break
        c.path.append((wx, y, wz))
        walked += 1
        c.pump(0.22)
    print(f"=== walked {walked} steps, final pos ~({wp[-1][0]:.1f}, {y:.1f}, {wp[-1][1]:.1f})")

    # snapshot
    fx, fy, fz = (c.path[-1] if c.path else (c.pos[0], c.pos[1], c.pos[2]))
    players = []
    for eid, e in c.entities.items():
        d = math.dist((e["x"], e["z"]), (fx, fz))
        players.append(dict(name=e["name"], uuid=e["uuid"], x=e["x"], y=e["y"], z=e["z"], dist=round(d, 1)))
    players.sort(key=lambda p: p["dist"])
    print(f"=== snapshot lobi: {len(players)} visible players")
    lob = dict(chunks={f"{k[0]},{k[1]}": v for k, v in c.heights.items()},
               path=list(c.path), players=players,
               bot=dict(x=fx, y=fy, z=fz), walked=walked,
               when=time.strftime("%Y-%m-%d %H:%M:%S"))

    # hop to a live player shop warp (hubs are instanced -> no players there)
    print("=== hop server skyblock -> player shop warp")
    c.heights.clear()
    c.entities.clear()
    c.path.clear()
    c.cmd("server skyblock")
    time.sleep(6)
    c.pump(6)
    c.tab("/owarp ")
    c.pump(3)
    c.cmd("owarp Doqukan")
    t0 = time.time()
    while time.time() - t0 < 20:
        c.pump(0.5)
        if c.pos and math.dist(c.pos, (7781.6, 39.0, 7781.5)) > 200:
            break
    time.sleep(1)
    c.pump(12)
    # walk a small ring at the shop to trigger entity tracking
    bx2, bz2 = (c.pos or (0, 0, 0))[0], (c.pos or (0, 0, 0))[2]
    y2 = (c.pos or (0, 0, 0))[1]
    yaw2 = 0.0
    for i in range(24):
        ang = i * math.pi / 12
        wx2, wz2 = bx2 + 12 * math.cos(ang), bz2 + 12 * math.sin(ang)
        yaw2 = (yaw2 + 15.0) % 360.0
        gy = ground_y(c, wx2, wz2)
        if gy is not None and y2 - 25 <= gy <= y2 + 4:
            y2 = gy
        try:
            c.send(0x15, struct.pack(">dddff", wx2, y2, wz2, yaw2, 0.0) + b"\x01")
            c.path.append((wx2, y2, wz2))
        except Exception:
            break
        c.pump(0.2)
    c.pump(6)
    print(f"=== shop spawn types: {sorted(c.spawn_counts.items(), key=lambda kv: -kv[1])[:10]}")
    fx2, fy2, fz2 = c.pos if c.pos else (7781.6, 39.0, 7781.5)
    players2 = []
    for eid, e in c.entities.items():
        d2 = math.dist((e["x"], e["z"]), (fx2, fz2))
        players2.append(dict(name=e["name"], uuid=e["uuid"], x=e["x"], y=e["y"], z=e["z"], dist=round(d2, 1)))
    players2.sort(key=lambda p: p["dist"])
    print(f"=== snapshot skyblock spawn: {len(players2)} visible players")
    spw = dict(chunks={f"{k[0]},{k[1]}": v for k, v in c.heights.items()},
               path=list(c.path), players=players2,
               bot=dict(x=fx2, y=fy2, z=fz2), walked=0,
               when=time.strftime("%Y-%m-%d %H:%M:%S"))
    for p in players[:25]:
        print(f"  {p['name']:<16} x={p['x']:8.1f} y={p['y']:6.1f} z={p['z']:8.1f} d={p['dist']:6.1f}")

    # leave
    try:
        c.s.close()
    except Exception:
        pass
    print("=== LEFT server (socket closed)")

    with open("/home/user/knight/lobby_capture.json", "w") as f:
        json.dump(lob, f)
    with open("/home/user/knight/spawn_capture.json", "w") as f:
        json.dump(spw, f)
    print(f"=== saved lobby_capture.json ({len(lob['chunks'])} chunks) + "
          f"spawn_capture.json ({len(spw['chunks'])} chunks)")


if __name__ == "__main__":
    main()
