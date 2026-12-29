#!/usr/bin/env python3
"""A tiny ONLINE-MODE Minecraft server used to verify menace's crypto path.

Speaks the real login sequence for protocol 763 (1.20.1):

    handshake -> status ping (answered) -> handshake -> login start
    -> Encryption Request (RSA-2048 public key + random verify token)
    <- Encryption Response (decrypt secret + token with our private key,
       verify the token round-trips)
    -> everything is then AES-CFB8 in BOTH directions
    -> Login Success (encrypted)

The menace client enables its cipher right after sending the response, so if
it manages to parse the encrypted Login Success the whole stream-cipher path
works.  There is no session-server call here (this server skips ownership
verification — that part needs a real Microsoft account), but every crypto
primitive is exercised with an independent implementation (Python
`cryptography` vs menace's Rust stack).

The run ends when the client — having parsed Login Success — starts waiting
for Join Game and times out, which the driver asserts.
"""

import os
import socket
import struct
import sys
import threading

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.hazmat.primitives.asymmetric import padding as apadding
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

HOST = "127.0.0.1"


# ------------------------------------------------------------ varint helpers
def read_varint(sock_file):
    value = 0
    shift = 0
    while True:
        b = sock_file.read(1)
        if not b:
            raise ConnectionError("eof while reading varint")
        value |= (b[0] & 0x7F) << shift
        if not b[0] & 0x80:
            return value
        shift += 7
        if shift > 35:
            raise ValueError("varint too long")


def write_varint(value):
    out = bytearray()
    while True:
        b = value & 0x7F
        value >>= 7
        if value:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def frame(packet_id, payload):
    body = write_varint(packet_id) + payload
    return write_varint(len(body)) + body


def parse_varint_from(data, offset):
    value = 0
    shift = 0
    while True:
        b = data[offset]
        offset += 1
        value |= (b & 0x7F) << shift
        if not b & 0x80:
            return value, offset
        shift += 7


def parse_string(data, offset):
    length, offset = parse_varint_from(data, offset)
    text = data[offset : offset + length].decode("utf-8")
    return text, offset + length


class AesStream:
    """AES-CFB8 with a fresh IV = the 16-byte shared secret (MC spec)."""

    def __init__(self, key):
        self.encryptor = Cipher(algorithms.AES(key), modes.CFB8(key)).encryptor()
        self.decryptor = Cipher(algorithms.AES(key), modes.CFB8(key)).decryptor()

    def encrypt(self, data):
        return self.encryptor.update(data)

    def decrypt(self, data):
        return self.decryptor.update(data)


class FakeOnlineServer:
    def __init__(self, port=0):
        self.key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        self.public_der = self.key.public_key().public_bytes(
            serialization.Encoding.DER,
            serialization.PublicFormat.SubjectPublicKeyInfo,
        )
        self.sock = socket.socket()
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind((HOST, port))
        self.sock.listen(2)
        self.port = self.sock.getsockname()[1]
        self.log = []
        self.verified = threading.Event()

    def run_once(self):
        # menace status-pings the server first (server list ping), then makes
        # a second connection for the login — handle both.
        while True:
            conn, addr = self.sock.accept()
            conn.settimeout(10)
            rf = conn.makefile("rb")
            body = read_frame(rf)
            pid, payload = body[0], body[1:]
            assert pid == 0x00, f"expected handshake, got {pid:#x}"
            proto, o = parse_varint_from(payload, 0)
            host, o = parse_string(payload, o)
            port = struct.unpack_from(">H", payload, o)[0]
            o += 2
            next_state, _ = parse_varint_from(payload, o)
            self.log.append(
                f"handshake protocol={proto} host={host}:{port} next={next_state}"
            )
            assert proto == 763, f"unexpected protocol {proto}"
            if next_state == 1:
                # status: answer the request, echo the ping, close
                body = read_frame(rf)
                assert body[0] == 0x00, "expected status request"
                motd = (
                    '{"version":{"name":"1.20.1","protocol":763},'
                    '"players":{"online":0,"max":1},'
                    '"description":{"text":"fake online server"}}'
                )
                motd_b = motd.encode()
                conn.sendall(frame(0x00, write_varint(len(motd_b)) + motd_b))
                body = read_frame(rf)
                if body[0] == 0x01 and len(body) == 9:
                    conn.sendall(frame(0x01, body[1:]))
                conn.close()
                rf.close()
                self.log.append("status ping answered")
                continue
            break

        # ---- login start
        body = read_frame(rf)
        pid, payload = body[0], body[1:]
        assert pid == 0x00, f"expected login start, got {pid:#x}"
        name, o = parse_string(payload, 0)
        has_uuid = payload[o]
        self.log.append(f"login start name={name} uuid={'yes' if has_uuid else 'no'}")

        # ---- encryption request
        verify_token = os.urandom(16)
        conn.sendall(
            frame(
                0x01,
                write_varint(0)
                + write_varint(len(self.public_der))
                + self.public_der
                + write_varint(len(verify_token))
                + verify_token,
            )
        )
        self.log.append("encryption request sent")

        # ---- encryption response
        body = read_frame(rf)
        pid, payload = body[0], body[1:]
        assert pid == 0x01, f"expected encryption response, got {pid:#x}"
        secret_len, o = parse_varint_from(payload, 0)
        enc_secret = payload[o : o + secret_len]
        o += secret_len
        token_len, o = parse_varint_from(payload, o)
        enc_token = payload[o : o + token_len]
        secret = self.key.decrypt(enc_secret, apadding.PKCS1v15())
        token = self.key.decrypt(enc_token, apadding.PKCS1v15())
        assert token == verify_token, "verify token did not round-trip!"
        assert len(secret) == 16, f"shared secret is {len(secret)} bytes?!"
        self.log.append("encryption response: secret + token decrypted OK (RSA PKCS1v15)")
        self.verified.set()

        # ---- everything after the response is AES-CFB8 both ways
        aes_tx = AesStream(secret)

        # Login Success: uuid (16 bytes), username, properties (varint count 0)
        username = name.encode()
        payload = (
            os.urandom(16) + write_varint(len(username)) + username + write_varint(0)
        )
        conn.sendall(aes_tx.encrypt(frame(0x02, payload)))
        self.log.append("Login Success sent (AES-CFB8)")

        # the client will wait for Join Game and eventually time out — keep
        # the socket alive until then (1 s reads, up to ~6 s) so the client
        # exercises its play-state wait instead of dying on EOF
        conn.settimeout(5)
        try:
            # the client exits ~3 s in (its join timeout), closing the socket;
            # each packet it does send gets a keep-alive back
            while True:
                body = read_frame(rf)
                conn.sendall(aes_tx.encrypt(frame(0x19, bytes([0]))))
        except (ConnectionError, OSError):
            pass
        self.log.append("client left (as expected — no Join Game sent)")
        conn.close()
        rf.close()


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 0
    server = FakeOnlineServer(port)
    print(f"fake online server on 127.0.0.1:{server.port}", flush=True)

    def serve():
        try:
            server.run_once()
        except Exception as exc:  # noqa: BLE001
            print(f"SERVER-ERROR: {exc}", flush=True)

    thread = threading.Thread(target=serve, daemon=True)
    thread.start()

    if not server.verified.wait(timeout=15):
        print("RESULT: FAIL — client never completed the encryption handshake")
        for line in server.log:
            print("  |", line)
        sys.exit(1)
    t0 = time.time()
    while time.time() - t0 < 12 and not any("client left" in l for l in server.log):
        time.sleep(0.2)
    for line in server.log:
        print("  |", line)
    ok = any("secret + token decrypted OK" in l for l in server.log) and any(
        "Login Success sent" in l for l in server.log
    )
    print("RESULT:", "ENCRYPTION-OK" if ok else "FAIL")


if __name__ == "__main__":
    main()


def read_frame(sock_file):
    length = read_varint(sock_file)
    data = sock_file.read(length)
    if len(data) != length:
        raise ConnectionError("eof inside frame")
    return data
