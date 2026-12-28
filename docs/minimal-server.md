# Minimal test server

The client is tested against a small offline-mode Paper 1.20.1 server. It is a
flat world with no natural spawning and no structures.

## Setup

1. Download Paper 1.20.1 build 196 (`paper-1.20.1-196.jar`, sha256
   `234a9b32098100c6fc116664d64e36ccdb58b5b649af0f80bcccb08b0255eaea`).
2. `tools/minimal-server/setup.sh <dir> <paper.jar>`
3. `tools/minimal-server/run.sh <dir>` (in a detached process, with
   `setsid nohup`), wait for `Done`, then stop it with `stop` in `cmd.txt`.
4. `python3 tools/minimal-server/patch-config.py <dir>/config/paper-world-defaults.yml`
5. Start the server again, then send `tools/minimal-server/gamerules.txt` one line
   at a time to `<dir>/cmd.txt`.

## What the settings do, and what they must not do

- **No natural spawning:** `doMobSpawning false` (game rule) and
  `spawn-limits: 0` (Paper). Verified: no spawn packets appear over 90 s.
- **Mobs still visible:** `spawn-monsters=true` and `spawn-animals=true`
  must stay on. Paper sends no SpawnEntity packets for mobs to the client while
  these are false, even for `/summon`ed mobs. Armor stands and items were
  always sent. This was the cause of the "entities never appear" bug.
- **No burning zombies in tests:** the superflat world is always day, so
  summon test zombies with `{NoAI:1b,Invulnerable:1b}`.
- **Peaceful removes hostile mobs:** do not use `/difficulty peaceful` in tests.
  Use `easy`.
- **Memory:** about 480 MB RSS when idle and 578 MB with test mobs loaded (flat over a 25 minute soak), with `-Xmx384M`. The client uses about 5 MB. The old
  vanilla world had 529 entities in a Watchdog crash on a 600 MB heap
  (`crash-2026-12-28_10.26.20`). Keep the world minimal to avoid that.

## Verified

- Attacks land: a normal zombie went from 20 to 3.36 HP through the gateway attack order
  (`tools/e2e/hit_check.py`).
- Setup script output matches the live server settings (`tools/minimal-server/setup.sh`).

## Test scripts

`tools/e2e/` holds the scripts used for checks (see its README):

- `order_test.py`: move, detour, chest, no-path, zombie attack (all pass).
- `topdown_test.py`: top-down ground click, chest click, zombie attack (all pass).
- `hit_check.py`: attack damage check.
- `capture_proxy.py`: logs server-to-client packet IDs, used to diagnose entity tracking.
