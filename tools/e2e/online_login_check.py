#!/usr/bin/env python3
"""End-to-end check of menace's online-mode login crypto against an
independent implementation (tools/e2e/fake_mc_server.py, Python cryptography).

Starts the fake server, runs the real `menace` binary against it (offline
auth — the fake server skips session-server verification but exercises RSA +
AES-CFB8 exactly like a real online-mode server), and asserts:

  1. the server successfully decrypted the Encryption Response (token + secret)
  2. the client parsed the ENCRYPTED Login Success (it then waits for Join
     Game and times out with the expected message)

Prerequisite: build first — `cargo build -p menace` (debug is fine).
"""

import subprocess
import sys
import time
import os
import threading

HERE = os.path.dirname(__file__)
ROOT = os.path.join(HERE, "..", "..")
MENACE = os.path.join(ROOT, "target", "debug", "menace")

sys.path.insert(0, HERE)
from fake_mc_server import FakeOnlineServer  # noqa: E402


def main() -> int:
    if not os.path.exists(MENACE):
        print("menace binary missing — run: cargo build -p menace")
        return 1

    server = FakeOnlineServer()

    def serve():
        try:
            server.run_once()
        except Exception as exc:  # noqa: BLE001
            import traceback
            print("SERVER-ERROR: " + traceback.format_exc())

    thread = threading.Thread(target=serve, daemon=True)
    thread.start()
    time.sleep(0.3)

    proc = subprocess.Popen(
        [
            MENACE,
            "--server", f"127.0.0.1:{server.port}",
            "--username", "Tester",
            "--headless",
            "--join-timeout", "3",
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    # hold stdin open (a REPL 'quit' would cut the join wait short); the
    # client exits on its own after the Join Game timeout
    try:
        stdout, stderr = proc.communicate(timeout=15)
    except subprocess.TimeoutExpired:
        proc.kill()
        stdout, stderr = proc.communicate()

    # give the server thread a moment to finish its log
    thread.join(timeout=5)

    for line in server.log:
        print("  |", line)
    print("--- menace output (tail) ---")
    for line in stdout.splitlines()[-8:]:
        print("  >", line)
    if stderr.strip():
        print("  stderr:", stderr.strip()[:400])

    ok = True
    if not any("secret + token decrypted OK" in line for line in server.log):
        print("FAIL: the server could not verify the client's encryption response")
        ok = False
    if not any("Login Success sent" in line for line in server.log):
        print("FAIL: server never got to send Login Success")
        ok = False
    if "timed out waiting for Join Game" not in stdout + stderr:
        print("FAIL: client did not reach the Join Game wait — encrypted Login "
              "Success was not parsed")
        ok = False
    if ok:
        print("ONLINE-LOGIN OK (RSA + AES-CFB8 + login state machine)")
        return 0
    return 1


if __name__ == "__main__":
    sys.exit(main())
