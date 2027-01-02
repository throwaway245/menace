#!/usr/bin/env python3
"""Live-server walk test for the menace headless bot.

Launches `menace --headless`, drives the REPL over stdin with timed
commands, logs everything the bot prints (chat, events, REPL answers),
and optionally walks far away from spawn with pathfinding (`goto`) or
manual input.  Position samples are taken through the REPL `pos`
command, so the run log shows the claimed position over time — smooth
monotonic progress with no snap-backs means the server accepted the
movement (a rubber-banding server answers corrections and the position
would jump backwards).

Usage:
  python3 tools/e2e/live_walk.py explore          # just join, look around, quit
  python3 tools/e2e/live_walk.py walk <dist>      # goto <dist> blocks east (+x), sample pos
  python3 tools/e2e/live_walk.py walkmanual <sec> # look east, hold W for <sec>

Env: MENACE_BIN, KNIGHT_USER (default Menace), KNIGHT_SERVER.
The transcript is saved to /tmp/live_walk.log.
"""

import os
import re
import subprocess
import sys
import threading
import time

BIN = os.environ.get("MENACE_BIN", "/home/user/menace/target/debug/menace")
SERVER = os.environ.get("KNIGHT_SERVER", "play.knightnw.com:25565")
USER = os.environ.get("KNIGHT_USER", "Menace")
PW = os.environ.get("KNIGHT_PW", "menace2027")
LOG = "/tmp/live_walk.log"

lines = []


def reader(proc):
    for raw in proc.stdout:
        line = raw.rstrip("\n")
        stamp = time.strftime("%H:%M:%S")
        text = f"{stamp} {line}"
        print(text, flush=True)
        lines.append(text)


def send(proc, cmd):
    print(f">>> {cmd}", flush=True)
    lines.append(f">>> {cmd}")
    try:
        proc.stdin.write(cmd + "\n")
        proc.stdin.flush()
        # an empty line flushes queued events/chat in the REPL loop
        time.sleep(0.3)
        proc.stdin.write("\n")
        proc.stdin.flush()
    except (BrokenPipeError, OSError) as e:
        print(f"  [stdin closed: {e}]", flush=True)


def pos_of(text):
    # matches both `position: (x, y, z)` (pos cmd) and `pos (x, y, z)` (status)
    m = re.search(r"pos(?:ition)?:?\s*\((-?[\d.]+),\s*(-?[\d.]+),\s*(-?[\d.]+)\)", text)
    return tuple(float(v) for v in m.groups()) if m else None


def main():
    mode = sys.argv[1] if len(sys.argv) > 1 else "explore"
    env = dict(os.environ)
    env["MENACE_DEBUG"] = "1"
    env["MENACE_TRACE"] = "1"
    for k in ("MENACE_PACK_MODE", "MENACE_PACK_DELAY_MS", "MENACE_NO_TELEPORT_ANNOUNCE"):
        if k in os.environ:
            env[k] = os.environ[k]
    proc = subprocess.Popen(
        [BIN, "--headless", "--server", SERVER, "--username", USER],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT, text=True, bufsize=1, env=env,
        cwd="/home/user/menace",
    )
    t = threading.Thread(target=reader, args=(proc,), daemon=True)
    t.start()

    samples = []

    def prep():
        """AuthMe: /login if already registered, else /register.  Safe to
        send both: a redundant one just errors in chat."""
        send(proc, f"cmd login {PW}")
        time.sleep(3)
        send(proc, f"cmd register {PW} {PW}")
        time.sleep(6)
        send(proc, f"cmd login {PW}")
        time.sleep(8)


    def sample(tag):
        before = len(lines)
        send(proc, "pos")
        time.sleep(1.5)  # let the answer arrive
        got = None
        for line in lines[before:]:
            got = pos_of(line) or got
        if got:
            samples.append((tag, time.time(), got))
            print(f"  [sample {tag}] {got}", flush=True)
        return got

    try:
        # --- join and settle; the server may need auth / lobby steps
        time.sleep(18)
        prep()
        send(proc, "status")
        time.sleep(2)
        start = sample("spawn")
        send(proc, "inv")
        time.sleep(1)

        if mode == "surv":
            send(proc, "cmd " + os.environ.get("KNIGHT_BACKEND", "survival"))
            time.sleep(45)
            send(proc, "status")
            time.sleep(2)
            sample("survival-idle")

        if mode == "explore":
            send(proc, "container")
            time.sleep(1)
            send(proc, "health")
            time.sleep(10)
            sample("after-idle")


        elif mode == "probe":
            # optional backend switch (KNIGHT_BACKEND), default: stay in lobby
            backend = os.environ.get("KNIGHT_BACKEND", "")
            if backend:
                send(proc, f"cmd {backend}")
                time.sleep(20)
                send(proc, "status")
                time.sleep(2)
                start = sample("backend-spawn")
            for label, yaw in [("east", -90), ("west", 90), ("north", 180), ("south", 0)]:
                send(proc, f"look {yaw} 0")
                time.sleep(1)
                send(proc, "input w")
                time.sleep(10)
                send(proc, "input")
                time.sleep(1)
                sample(label)
            send(proc, "scan stone 4")
            time.sleep(2)
            send(proc, "block")
            time.sleep(1)

        elif mode == "query":
            send(proc, "cmd " + os.environ.get("KNIGHT_BACKEND", "survival"))
            time.sleep(20)
            sample("spawn")
            send(proc, "goto 16 16")
            time.sleep(35)
            sample("at-obstacle")
            for coords in ["17 71 16","17 72 16","17 73 16","17 74 16","17 75 16",
                           "18 72 16","18 73 16","18 74 16",
                           "17 73 15","17 73 17","17 72 15","17 72 17",
                           "16 72 16","16 73 16","17 76 16"]:
                send(proc, f"block {coords}")
                time.sleep(1.2)
            sample("query-end")

        elif mode == "turnprobe":
            # survival, walk east, snap-turn north WHILE moving, then back east
            send(proc, "cmd " + os.environ.get("KNIGHT_BACKEND", "survival"))
            time.sleep(20)
            sample("spawn")
            send(proc, "look -90 0")
            time.sleep(1)
            send(proc, "input w")
            time.sleep(4)
            sample("east-before-turn")
            send(proc, "look 180 0")  # 90-degree snap while moving
            time.sleep(8)
            sample("after-north-snap")
            send(proc, "look -90 0")  # snap back east while moving
            time.sleep(8)
            sample("after-east-snap")
            send(proc, "input")
            time.sleep(1)

        elif mode == "dirprobe":
            # west FIRST (order-vs-direction control), 8s per direction
            for label, yaw in [("west", 90), ("east", -90), ("north", 180), ("south", 0)]:
                send(proc, f"look {yaw} 0")
                time.sleep(1)
                send(proc, "input w")
                time.sleep(8)
                send(proc, "input")
                time.sleep(1)
                sample(label)

        elif mode in ("walk", "walkmanual"):
            # lobby -> survival backend (Velocity switch: expect a fresh join)
            send(proc, "cmd " + os.environ.get("KNIGHT_BACKEND", "survival"))
            time.sleep(20)
            send(proc, "status")
            time.sleep(2)
            start = sample("survival-spawn")
            send(proc, "inv")
            time.sleep(1)
            if start is None:
                print("no survival position yet; aborting walk", flush=True)
            else:
                sx, sy, sz = start
                if mode == "walk":
                    dist = float(sys.argv[2]) if len(sys.argv) > 2 else 300
                    wdx = float(os.environ.get("KNIGHT_WALK_DX", "1"))
                    wdz = float(os.environ.get("KNIGHT_WALK_DZ", "0"))
                    send(proc, f"goto {sx + dist * wdx:.0f} {sz + dist * wdz:.0f}")
                    deadline = time.time() + 60 + dist / 3.0  # ~3 m/s budget + slack
                    while time.time() < deadline:
                        time.sleep(20)
                        p = sample("enroute")
                        if p and abs(p[0] - (sx + dist * wdx)) < 4 and abs(p[2] - (sz + dist * wdz)) < 4:
                            break
                else:
                    secs = float(sys.argv[2]) if len(sys.argv) > 2 else 120
                    import math as _math
                    _dx = float(os.environ.get("KNIGHT_WALK_DX", "1"))
                    _dz = float(os.environ.get("KNIGHT_WALK_DZ", "0"))
                    _yaw = _math.degrees(_math.atan2(-_dx, _dz))
                    send(proc, f"look {_yaw:.1f} 0")  # face walk direction
                    time.sleep(1)
                    send(proc, "input w")
                    end = time.time() + secs
                    while time.time() < end:
                        time.sleep(15)
                        sample("manual")
                    send(proc, "input")
                fin = sample("final")
                send(proc, "chunk")
                time.sleep(1)
                send(proc, "status")
                time.sleep(2)
                if fin:
                    bx, by, bz = int(fin[0] // 1), int(fin[1] // 1), int(fin[2] // 1)
                    # the block below the feet and the one at the feet:
                    # these come from server-sent chunks at the destination
                    send(proc, f"block {bx} {by-1} {bz}")
                    time.sleep(2)
                    # dig the block we stand on: a server BlockChange echo
                    # proves the server sees us here and accepts actions
                    send(proc, f"dig {bx} {by-1} {bz}")
                    time.sleep(6)
                    sample("after-dig")
                send(proc, "stop")
                time.sleep(2)
        send(proc, "status")
        time.sleep(2)
    finally:
        try:
            proc.stdin.write("\nquit\n")
            proc.stdin.flush()
        except Exception:
            pass
        try:
            proc.wait(timeout=10)
        except Exception:
            proc.kill()
        with open(LOG, "w") as f:
            f.write("\n".join(lines))
        print(f"\ntranscript -> {LOG}", flush=True)
        if samples:
            print("position samples:")
            for tag, ts, p in samples:
                print(f"  {tag:>9} ({ts - samples[0][1]:6.1f}s) x={p[0]:.1f} y={p[1]:.1f} z={p[2]:.1f}")
        bad = [l for l in lines if re.search(r"disconnect|moved too|invalid|kick|flying is not|rubber|correction", l, re.I)]
        if bad:
            print("suspicious lines:")
            for l in bad:
                print(" ", l)


if __name__ == "__main__":
    main()
