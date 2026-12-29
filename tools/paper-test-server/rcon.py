#!/usr/bin/env python3
"""Minimal RCON client (stdlib only) for the local Paper test server.

    python3 rcon.py --password menace-local "time set day" "weather clear"

Prints each command's server response, one per line.
"""

import argparse
import socket
import struct
import sys

SERVERDATA_AUTH = 3
SERVERDATA_EXECCOMMAND = 2


def _recv_exact(sock, n):
    data = b""
    while len(data) < n:
        chunk = sock.recv(n - len(data))
        if not chunk:
            raise ConnectionError("RCON connection closed")
        data += chunk
    return data


def _send(sock, req_id, ptype, body):
    payload = body.encode("utf-8") + b"\x00\x00"
    sock.sendall(struct.pack("<iii", len(payload) + 8, req_id, ptype) + payload)


def _recv(sock):
    (length,) = struct.unpack("<i", _recv_exact(sock, 4))
    data = _recv_exact(sock, length)
    req_id, ptype = struct.unpack("<ii", data[:8])
    return req_id, ptype, data[8:-2].decode("utf-8", errors="replace")


def command(host, port, password, cmd, timeout=10.0):
    with socket.create_connection((host, port), timeout=timeout) as sock:
        _send(sock, 1, SERVERDATA_AUTH, password)
        req_id, _, _ = _recv(sock)
        if req_id == -1:
            raise PermissionError("RCON authentication failed")
        _send(sock, 2, SERVERDATA_EXECCOMMAND, cmd)
        _, _, body = _recv(sock)
        return body


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=25575)
    parser.add_argument("--password", default="menace-local")
    parser.add_argument("commands", nargs="+")
    args = parser.parse_args(argv)
    status = 0
    for cmd in args.commands:
        try:
            print(command(args.host, args.port, args.password, cmd))
        except (OSError, PermissionError, ConnectionError) as err:
            print(f"rcon error for {cmd!r}: {err}", file=sys.stderr)
            status = 1
    return status


if __name__ == "__main__":
    sys.exit(main())
