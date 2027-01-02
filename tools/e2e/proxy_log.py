#!/usr/bin/env python3
"""Transparent logging TCP proxy for live packet capture.

Listens on 127.0.0.1:25566, forwards to play.knightnw.com:25565 (env
PROXY_TARGET / PROXY_PORT override).  Two jobs:

1. Rewrite the handshake virtual-host to the real one
   (play.knightnw.com) — Velocity routes on it and drops connections
   whose host is 127.0.0.1.
2. Passively log packet boundaries with timestamps.  Serverbound
   (C->S) movement packets (763 ids 0x14 pos, 0x15 pos+rot, 0x16 rot,
   0x17 on-ground), teleport confirms (0x00) and Player Input (0x1F)
   are decoded field-by-field; clientbound (S->C) Synchronize Player
   Position (0x3C) likewise.  Compression framing is detected
   opportunistically (successful zlib payload, or a dataLen==0 header
   in front of a known play id) and then assumed.

Used to see exactly what yaw/position/onGround a client claims while
walking, e.g. to diagnose anticheat setbacks on Knight Network.
"""

import os
import socket
import struct
import threading
import time
import zlib

TARGET = os.environ.get("PROXY_TARGET", "play.knightnw.com:25565")
PORT = int(os.environ.get("PROXY_PORT", "25566"))
REWRITE_HOST = os.environ.get("PROXY_HOST", "play.knightnw.com")
host, tport = TARGET.rsplit(":", 1)
TPORT = int(tport)


def stamp():
    return time.strftime("%H:%M:%S") + f".{(time.time() % 1) * 1000:03.0f}"


def read_varint(buf, pos):
    result = 0
    shift = 0
    while pos < len(buf) and shift < 35:
        b = buf[pos]
        pos += 1
        result |= (b & 0x7F) << shift
        if not (b & 0x80):
            return result, pos
        shift += 7
    return None, pos


def enc_varint(v):
    out = bytearray()
    while True:
        b = v & 0x7F
        v >>= 7
        if v:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def rewrite_handshake(pkt):
    """pkt: [id][proto][host string][port u16][next state][trailing].
    Return reframed packet with host replaced, or None if unparseable."""
    pid, p = read_varint(pkt, 0)
    if pid != 0:
        return None
    proto, p = read_varint(pkt, p)
    hlen, p = read_varint(pkt, p)
    if proto is None or hlen is None or p + hlen + 2 > len(pkt):
        return None
    orig_host = pkt[p:p + hlen].decode("utf-8", "replace")
    p += hlen
    p += 2  # port
    nxt, p = read_varint(pkt, p)
    if nxt is None:
        return None
    trailing = pkt[p:]
    nh = REWRITE_HOST.encode()
    inner = (enc_varint(0) + enc_varint(proto) + enc_varint(len(nh)) + nh
             + struct.pack(">H", TPORT) + enc_varint(nxt) + trailing)
    print(f"{stamp()} C2S HANDSHAKE host={orig_host!r} proto={proto} "
          f"next={nxt} -> rewritten to {REWRITE_HOST}:{TPORT}", flush=True)
    return enc_varint(len(inner)) + inner


class StreamParser:
    """Packet-boundary parser + field logger for one direction."""

    def __init__(self, direction, sink):
        self.buf = bytearray()
        self.direction = direction
        self.sink = sink
        self.comp = False

    def feed(self, data):
        self.buf += data
        while True:
            pkt = self._extract()
            if pkt is None:
                return
            self._log(pkt)

    def _extract(self):
        total, pos = read_varint(self.buf, 0)
        if total is None or total > 1 << 24 or len(self.buf) < pos + total:
            return None
        raw = bytes(self.buf[pos:pos + total])
        del self.buf[:pos + total]
        return self._unwrap(raw)

    def _unwrap(self, raw):
        if self.comp:
            dlen, p = read_varint(raw, 0)
            if dlen is None:
                return raw
            if dlen == 0:
                return raw[p:]
            try:
                inner = zlib.decompress(raw[p:])
                return inner if len(inner) == dlen else raw[p:]
            except zlib.error:
                return raw[p:]
        # Not known-compressed yet: raw unless compression is evident.
        dlen, p = read_varint(raw, 0)
        if dlen:
            try:
                inner = zlib.decompress(raw[p:])
            except zlib.error:
                inner = None
            if inner is not None and len(inner) == dlen:
                self.comp = True
                return inner
        elif dlen == 0:
            id2, _ = read_varint(raw, p)
            if id2 in (0x14, 0x15, 0x16, 0x17, 0x1F, 0x3C):
                self.comp = True
                return raw[p:]
        return raw

    def _log(self, pkt):
        pid, p = read_varint(pkt, 0)
        if pid is None:
            self.sink(f"{stamp()} {self.direction} BADFRAMING len={len(pkt)} hex={pkt[:24].hex()}")
            return
        payload = pkt[p:]
        extra = ""
        try:
            extra = self._decode(pid, payload)
        except Exception as e:  # logging must never kill forwarding
            extra = f" decode-err:{e}"
        self.sink(f"{stamp()} {self.direction} id=0x{pid:02X} len={len(payload)}{extra}")

    def _decode(self, pid, pl):
        if self.direction == "C2S":
            if pid == 0x15 and len(pl) >= 33:
                x, y, z, yaw, pitch = struct.unpack(">dddff", pl[:32])
                return (f" POSROT x={x:.4f} y={y:.4f} z={z:.4f} "
                        f"yaw={yaw:.3f} pitch={pitch:.3f} og={pl[32]}")
            if pid == 0x14 and len(pl) >= 25:
                x, y, z = struct.unpack(">ddd", pl[:24])
                return f" POS x={x:.4f} y={y:.4f} z={z:.4f} og={pl[24]}"
            if pid == 0x16 and len(pl) >= 9:
                yaw, pitch = struct.unpack(">ff", pl[:8])
                return f" ROT yaw={yaw:.3f} pitch={pitch:.3f} og={pl[8]}"
            if pid == 0x17 and len(pl) >= 1:
                return f" OG {pl[0]}"
            if pid == 0x00 and len(pl) <= 5:
                v, _ = read_varint(pl, 0)
                return f" CONFIRM tid={v}"
            if pid == 0x1F:
                return f" INPUT hex={pl.hex()}"
        else:
            if pid == 0x3C and len(pl) >= 33:
                x, y, z, yaw, pitch = struct.unpack(">dddff", pl[:32])
                flags = pl[32]
                tid = None
                if len(pl) > 33:
                    tid, _ = read_varint(pl, 33)
                return (f" SYNCPOS x={x:.4f} y={y:.4f} z={z:.4f} yaw={yaw:.2f} "
                        f"pitch={pitch:.2f} flags=0x{flags:02X} tid={tid}")
        return ""


def pump(src, dst, direction, logw, rewrite_first=False):
    parser = StreamParser(direction, logw)
    first_pending = rewrite_first
    hold = bytearray()
    try:
        while True:
            data = src.recv(65536)
            if not data:
                break
            if first_pending:
                # Buffer until the first complete packet, rewrite its
                # handshake host, forward; then stream.
                hold += data
                total, pos = read_varint(hold, 0)
                if total is None or len(hold) < pos + total:
                    continue
                packet = bytes(hold[pos:pos + total])
                rest = bytes(hold[pos + total:])
                framed = rewrite_handshake(packet)
                out = framed if framed is not None else bytes(hold[:pos + total])
                parser.feed(bytes(hold[:pos + total]))
                dst.sendall(out)
                if rest:
                    dst.sendall(rest)
                    parser.feed(rest)
                first_pending = False
                hold = bytearray()
                continue
            dst.sendall(data)
            parser.feed(data)
    except (OSError, Exception):
        pass
    finally:
        try:
            dst.shutdown(socket.SHUT_WR)
        except OSError:
            pass


def main():
    ls = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    ls.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    ls.bind(("127.0.0.1", PORT))
    ls.listen(1)
    print(f"{stamp()} proxy listening 127.0.0.1:{PORT} -> {TARGET}", flush=True)

    def logw(line):
        print(line, flush=True)

    # The bot opens a short status connection first, then the real
    # login connection; serve connections sequentially until killed.
    while True:
        cli, _ = ls.accept()
        srv = socket.create_connection((host, TPORT))
        print(f"{stamp()} connected {TARGET}", flush=True)
        t1 = threading.Thread(target=pump, args=(cli, srv, "C2S", logw, True), daemon=True)
        t2 = threading.Thread(target=pump, args=(srv, cli, "S2C", logw, False), daemon=True)
        t1.start()
        t2.start()
        t1.join()
        t2.join()
        print(f"{stamp()} proxy connection done", flush=True)
        try:
            cli.close()
            srv.close()
        except OSError:
            pass


if __name__ == "__main__":
    main()
