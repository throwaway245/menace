# Lightweight Paper test server

A local Paper 1.20.1 server set up for testing the Menace client without the
noise of a normal world:

| setting | value |
| --- | --- |
| world | flat (`level-type=minecraft:flat`), no structures |
| mobs / animals / NPCs | not spawned (`doMobSpawning false`, `spawn-*=false`) |
| day/night cycle | on (`doDaylightCycle true`), weather held clear |
| auth | offline mode, port `25565` |
| control | RCON on `25575` (password `menace-local` by default) |

## Run it

```bash
tools/paper-test-server/start.sh              # server in the foreground
DEMO=1 tools/paper-test-server/start.sh       # also op the bot and summon armored test mobs
```

The first run downloads the pinned Paper build (`196`) and checks its SHA-256.
Everything lives in `tools/paper-test-server/.server/` (git-ignored); delete that
directory to start from a fresh world. `server.properties` is only written when it
doesn't exist yet, so local edits survive restarts.

Then start the client:

```bash
./target/debug/menace --server 127.0.0.1:25565 --username Menace --port 8080
```

## Sending commands

```bash
python3 tools/paper-test-server/rcon.py "time set day" "gamerule doDaylightCycle true"
```

## Environment overrides

| variable | default | meaning |
| --- | --- | --- |
| `MENACE_PAPER_DIR` | `tools/paper-test-server/.server` | server directory |
| `MENACE_PAPER_JAR` | — | use an existing Paper jar and skip the download |
| `MENACE_PAPER_MEM` | `640M` | JVM max heap (the box is small; keep it low) |
| `MENACE_RCON_PASS` | `menace-local` | RCON password (must match `server.properties`) |
| `MENACE_PLAYER` | `Menace` | username opped by `DEMO=1` |
