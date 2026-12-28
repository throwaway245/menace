"""Logging TCP proxy: client :25566 <-> Paper :25565. Counts packet IDs per direction."""
import socket, threading, zlib, collections, sys, time

LISTEN = ('127.0.0.1', 25566)
TARGET = ('127.0.0.1', 25565)
counts = {'c2s': collections.Counter(), 's2c': collections.Counter()}
lock = threading.Lock()
log = open('/home/user/e2e/capture.log', 'a', buffering=1)

def read_varint(buf, pos):
    val = shift = 0
    while True:
        b = buf[pos]; pos += 1
        val |= (b & 0x7f) << shift; shift += 7
        if not b & 0x80: return val, pos

class Pump:
    def __init__(self, direction):
        self.dir = direction; self.buf = b''; self.threshold = -1; self.state = 'login'
    def feed(self, data):
        self.buf += data
        while True:
            try:
                length, p = read_varint(self.buf, 0)
            except IndexError:
                return
            if len(self.buf) < p + length: return
            frame = self.buf[p:p + length]; self.buf = self.buf[p + length:]
            body = frame
            if self.threshold >= 0:
                dlen, q = read_varint(frame, 0)
                body = zlib.decompress(frame[q:]) if dlen else frame[q:]
            pid, q = read_varint(body, 0)
            payload = body[q:]
            if self.dir == 's2c':
                if self.state == 'login' and pid == 0x03:
                    self.threshold = read_varint(payload, 0)[0]
                if self.state == 'login' and pid == 0x02:
                    self.state = 'play'
            with lock:
                counts[self.dir][(self.state, pid)] += 1
                if self.dir == 's2c' and self.state == 'play' and pid in (0x01, 0x03, 0x00):
                    log.write(f"{time.strftime('%H:%M:%S')} s2c play 0x{pid:02X} len={len(payload)} head={payload[:24].hex()}\n")

def pipe(src, dst, pump):
    try:
        while True:
            d = src.recv(65536)
            if not d: break
            pump.feed(d)
            dst.sendall(d)
    except OSError:
        pass
    finally:
        for s in (src, dst):
            try: s.shutdown(socket.SHUT_RDWR)
            except OSError: pass

def handle(client):
    server = socket.create_connection(TARGET)
    threading.Thread(target=pipe, args=(client, server, Pump('c2s')), daemon=True).start()
    pipe(server, client, Pump('s2c'))

def dump():
    while True:
        time.sleep(10)
        with lock:
            s = {f"{k[0]}:0x{k[1]:02X}": v for k, v in counts['s2c'].most_common(12)}
            log.write(f"--- s2c top: {s}\n")

threading.Thread(target=dump, daemon=True).start()
srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(LISTEN); srv.listen(4)
while True:
    c, _ = srv.accept()
    threading.Thread(target=handle, args=(c,), daemon=True).start()
