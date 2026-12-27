# Changelog

All notable changes to Menace are documented here.  The project follows
[Semantic Versioning](https://semver.org/).

## [0.2.0] — 2026-12-27

### Fixed

- **Sections with many distinct states no longer collapse.**  `Section::from_blocks`
  stopped at 128 unique palette entries and collapsed every remaining state onto
  palette index 0, so busy chunks (cave biomes, biome-varied terrain) rendered
  with wrong blocks.  The palette now holds the full set (up to 4096 states),
  with an O(1) lookup table instead of a linear scan.
- **`Section::set` keeps the non-air count truthful.**  It added 1 whenever the
  written value was non-air (even if the old value was already non-air) and
  never decremented on air, which made empty sections keep meshes and dirty
  chunks look non-empty.  It now accounts for the old value properly and no
  longer restores a stale `non_air` value from the pre-rebuild section.
- **World time now reaches the browser.**  `BotShared::snapshot()` sent
  `world_time: 0` regardless of the current state; it now carries the live
  value, so the `state` JSON reports a real clock.
- **Real latency at connect.**  The handshake used to fire the server-list ping
  and discard the result; the measured round trip is now stored and reported by
  `Bot::latency_ms()` and the gateway.
- **Play-state `Ping` packets are answered.**  The server's play-state ping is
  now echoed back as a `Pong`, matching vanilla and avoiding the
  "unresponsive client" kick.
- **Physics: the intended footprint is used for step-up.**  The step-up candidate
  was the swept position *plus* the full movement delta, which stopped players
  dead against one-block doorsteps.  The intended position is now checked first;
  if it fits through a 0.5/1.0 step, the player walks straight onto it.
- **Biome ids are clamped, not truncated.**  A modded server emitting biome ids
  above 255 no longer silently wraps them into wrong values.
- **Gateway debug builds no longer leak memory.**  `asset()` leaked a `String`
  per HTTP request in debug mode (`Box::leak`); it now reads the file from disk
  on each request (fresh files on refresh, no leak) and falls back to the
  embedded copy.
- **Chunk unloads no longer push a phantom block edit.**  A dirty chunk whose
  chunk had unloaded used to fabricate a block change at `(cx << 4, 0, cz << 4)`;
  the chunk-unload binary message already removes the browser's copy, so the
  edit was pure noise.
- **HTTP request parsing is bounded.**  Request line (8 KB), header count
  (128) and total header bytes (32 KB) are capped; oversized requests get a
  400 instead of an unbounded `BufReader`.

### Added

- `#![forbid(unsafe_code)]` in every crate (and CI enforcement).
- CI workflow (`.github/workflows/ci.yml`): workspace build + tests, release
  build, and an unsafe-code tripwire.
- New tests: palette round-trip past 128 states, non-air accounting, palette
  expansion from the uniform-air path, step-up onto a single block.
- `docs/` now matches the code (`/api/blocks` was listed but never existed).
- `MENACE_TRACE` unchanged; note that play-state `Ping`s are answered.

## [0.1.0] — 2026-12-27

First public snapshot.  It already includes offline login, encryption, chunk
decode/storage, movement/physics, digging/placing, chat, tab list, a WebGL2
browser client and a Rust library API — see the README for the full list.
