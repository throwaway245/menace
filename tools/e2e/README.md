# End-to-end checks

These run against a live stack: the minimal Paper server (see `docs/minimal-server.md`)
and the Menace client with its gateway on `localhost:8080`.

- `fake_gateway.py`: a Minecraft-free gateway that serves `web/` and streams a
  small synthetic world (hills, pond, tree, torches, glass box, two mobs) over
  the real wire format — for renderer work without a server.
- `smoke_browser.py`: boots headless Chromium (software WebGL) against
  `fake_gateway.py`, waits for the world to mesh, and takes day / night /
  underwater screenshots plus a WebGL error check.  `SMOKE OK` on success.
  Run it detached — software WebGL is slow.
- `order_test.py`: websocket test of move, detour, chest open, no-path, and zombie attack.
  Needs `websocket-client`. Expects the arena at x 55..85, z -25..5.
- `topdown_test.py`: browser test of top-down ground click, chest click, and zombie attack.
  Needs Playwright with Chromium. Run it detached, since software WebGL is slow.
- `hit_check.py`: summons a normal zombie, attacks it through the gateway, and reads its health
  with `data get` from the server console (`PAPER_CMD` sets the console file). Verified: 20 -> 3.36 HP.
- `capture_proxy.py`: TCP proxy on port 25566 to Paper on 25565. Logs the server-to-client
  packet IDs to `capture.log`. Point the client at `--server 127.0.0.1:25566` to use it.
  Paths in this script point at `/home/user/e2e`; adjust before use.

Both tests summon test mobs with `{NoAI:1b,Invulnerable:1b}`. Do not use peaceful difficulty.
