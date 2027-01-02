# Changelog

All notable changes to Menace are documented here.  The project follows
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- **Playable first-person browser client:** the held item's name now shows
  above the hotbar (vanilla-style fade) whenever the held slot/item changes;
  `E` opens the player inventory screen (armor, crafting, main, hotbar,
  off-hand) with pick-up/place, half-stack right-clicks, shift-click
  quick-move, 1–9 hotbar swaps and `Q` throw, driven by real window-0
  container clicks (the bot now tracks the cursor stack and the window-0
  revision id); `Q` outside a screen drops the held item.  Left click in
  first person attacks the entity under the crosshair (else digs, else
  swings), right click interacts with entities and uses the held item on
  blocks — at the exact hit position — or in the air (food, bows, compass
  menus), with off-hand fallback and repeat-while-held.  New gateway
  commands: `swing`, `drop`, `close_container`, and `place` accepts a
  `cursor` hit position; `PlaceBlock` gained a cursor too
  (`Bot::place_block_with_cursor`).
- **Zero-config Microsoft sign-in.** `--online` no longer requires registering
  your own Entra ID app: with no `--client-id` / `MENACE_CLIENT_ID` / config
  entry it uses a built-in public client id (`menace_auth::DEFAULT_CLIENT_ID`,
  Prism Launcher's published app id — a public identifier, not a secret), so a
  fresh clone signs in via the device-code flow as-is. The legacy
  `00000000402b5328` id does not work on the Azure endpoint (`AADSTS700016`,
  verified live); the built-in was verified live too (device code issued,
  token poll answers `authorization_pending`). Your own approved app still
  overrides via flag/env/config, unknown-app errors now say so, and the
  session file records which client id issued its refresh token.
- **Spec-correct Click Container packet (1.20.1/763).** The packet now starts with
  the Container ID (`u8`) per the protocol spec — it was missing entirely, which
  shifted every following field and made the packet undecodable by the server
  (ViaVersion reported the garbled bytes). The bot also fills in the changed-slots
  prediction from the live container view and sends the real window id; the
  layout regression test was updated to match.
- **`MENACE_TRACE=1` packet tracing.** Per-packet byte counts on the connection
  log, used to compare raw frames against the server's ViaVersion error reports.
- **`tools/research/` raw-protocol clients + notes.** Two dependency-free 1.20.1
  probe clients used against a ViaVersion (763 → 1.21.11) network, plus a README
  of verified wire-format findings (teleport-confirm shape, Client Information
  field count, Chat Command vs Chat Message, Click Container layout, heightmap
  packing, tab-complete discovery).
- **Sign in once, stay signed in (Microsoft online mode).** `--online` now
  saves the account's refresh token to `~/.cache/menace/session.json`
  (mode 0600) and renews the session silently on later runs — the
  device-code browser dance happens once per machine, not per launch.
  `--logout` forgets the saved session, `--fresh-signin` forces a new one,
  and the app client id can live in `~/.config/menace/config.json` instead
  of a flag/env var.
- **Lobby-server quality of life (Hypixel & friends):**
  - `--join "<command>"` runs a server command (e.g. `play arcade_dropper`)
    shortly after joining, `--join-delay`/`--join-timeout` control the
    timing (the Join Game wait is now configurable in `BotConfig` too);
  - the browser can now use the held item in the air (`H` key, or the new
    `use` gateway command) — that is what opens Hypixel's game-menu compass —
    and open containers render as a panel whose slots send real vanilla
    container clicks (new `click` gateway command), so minigames can be
    joined without leaving the browser;
  - `Resource Pack` is answered with an immediate decline instead of being
    ignored, so servers that wait for the response are not stalled.
- `tools/e2e/fake_mc_server.py` + `tools/e2e/online_login_check.py`: the
  online-mode login crypto is exercised end to end against an independent
  implementation (Python `cryptography`) — RSA-2048 decrypt of the shared
  secret and verify token, AES-CFB8 in both directions, and the client
  parsing the encrypted Login Success.
- Unit tests for the session store (round trip, 0600 permissions,
  incomplete files), the refresh-token request body, and Microsoft
  token-body parsing.

### Fixed

- **Constant teleport-back (rubber-banding) while walking.** Several physics
  mismatches made every claimed position disagree with the server's own
  movement simulation: the client auto-stepped onto full blocks and wall
  tops (its step-up tried heights up to 1.0 with no support check; vanilla
  steps at most 0.6), terminal walk/sprint speeds were a third of vanilla's
  (attribute values fed through a double friction model), and the strafe
  sign was mirrored (D strafed screen-left).  Step-up now only climbs
  supported surfaces ≤0.6, speeds are the real terminal values
  (0.2158/0.2806/0.0655 blocks/tick), strafe follows the documented
  right-positive convention, a movement packet is sent every tick like
  vanilla's `sendPosition`, and teleport corrections recompute `on_ground`
  at the new position instead of echoing the stale flag.  The web client's
  mouse look was inverted on both axes and is fixed to match.
- **Sky/stars rendering.** The sky shader sampled an equirectangular star
  texture (streaky squares at the zenith, blocks at the horizon) with a
  mirrored right vector (twilight glow opposite the sun), the night factor
  never reached full night, and the sun/moon discs were drawn twice their
  intended size and glowed through terrain below the horizon.  Stars are
  now sphere-tangent quads rotated with the celestial angle (like vanilla),
  the right vector/up are correct, night reaches 1.0, and the discs are
  half-size with horizon fade-out.
- **First-person hand/item rendering.** The arm was an oversized cube
  floating mid-screen above the held item, the rotation dropped a component
  (shearing faces), and non-block items were flat quads with transparent
  texels painted black.  The arm now only renders empty-handed (a forearm
  in from the bottom-right corner), blocks are properly rotated cubes at
  vanilla scale, and items are extruded sprites — front/back faces plus
  edge strips — like vanilla's generated item models, with alpha discard.

- **First Microsoft sign-in could not be saved.** The device-code request
  asked only for `XboxLive.signin`, so Microsoft issued no refresh token and
  the first sign-in failed at session-saving despite succeeding. It now
  requests `XboxLive.SignIn XboxLive.offline_access` (Prism Launcher's scope
  string for the built-in app id), matching the refresh-token flow
  `ensure_account` already implemented.
- **Third-party servers rendered as an empty sky.** When the `Join Game`
  registry codec did not contain the joined dimension's type (Knight's
  ViaVersion translation renames it), the fallback guessed `min_y 0 /
  height 256`. Every chunk section index was then shifted by 64 blocks and
  `section_count` was 16 instead of 24, so the chunk decoder stopped at the
  first all-empty section and *every* chunk decoded as air — the client saw
  nothing but sky and entities. Unknown dimension types now fall back to the
  vanilla-overworld bounds (−64..320), with a regression test and a
  `[join]` log line showing the resolved bounds.
- **The online-mode stream cipher was broken.** `Cfb8` cached a 16-byte
  keystream block and refilled it every 16 bytes, but standard CFB8 derives
  the keystream from `AES(register)` for *every single byte* — real servers
  could not decrypt anything menace sent (and vice versa).  It now matches
  a Python-`cryptography` reference vector (unit-tested), and the TCP
  connection keeps a separate cipher instance per direction (a shared
  register corrupts the stream as soon as reads and writes interleave).
  The Join Game wait also enforces its deadline now: it reads in 250 ms
  slices instead of blocking for the full socket timeout.
- **Gateway WebSocket framing desynced on fragmented frames.** The
  hand-written frame parser used exact reads per field and discarded
  partially-read bytes when the 250 ms read timeout fired mid-frame,
  permanently corrupting the stream (a stall during a large browser
  command could wedge the connection until reconnect).  Inbound bytes
  are now buffered and only complete frames consumed, so a frame
  drip-fed over any number of read timeouts parses intact
  (regression-tested).  The HTTP request reader got the same treatment
  in reverse: a buffered reader slurped the first WebSocket frames past
  the header terminator on upgrade and dropped them, so headers are now
  read byte-by-byte with nothing over-read.

### Performance

- **Web viewer FPS (browser + software WebGL alike):**
  - the night sky's stars are now sampled from a precomputed equirect
    texture instead of a per-pixel hash — removes the dominant per-pixel
    cost of the sky shader (measured 2.4x steady-state FPS headroom on
    SwiftShader: 5.9 -> 14.3 fps at 960x540);
  - dynamic resolution: while frame times are long the canvas backing store
    scales down to 0.5x and recovers towards 1x when there is headroom
    (`?scale=` pins it and disables the controller);
  - meshing is allocation-free: quads go straight into three reused
    Float32Array scratch buffers (no plain-array pushes, no per-chunk copy,
    no ~100k corner arrays per chunk);
  - computed light regions are cached per chunk (LRU, ~96 MB cap, keyed by
    the 3x3 neighbourhood signatures) so re-meshes restore lighting with a
    memcpy — warm light pass for 36 chunks dropped from 373 ms to 14 ms and
    a full remesh from 1076 ms to ~260 ms;
  - neighbour re-meshes after chunk loads are deferred ~120 ms and
    coalesced, ending the up-to-5x redundant remeshing during bulk loads;
  - entity vertices rebuild only when an entity's pose changes (servers
    stream at 5-20 Hz, not per frame), and the held block's light sample
    goes through the same 300 ms cache as mobs;
  - entity vertices are also **batched into one `bufferData` per frame**
    instead of one per entity (38–50 driver uploads/sec → 6–11 on the
    Knight lobby), and entity positions interpolate between snapshots so
    movement glides at any frame rate;
  - the mesh budget scales with the real frame time while a backlog exists
    (the fixed 8 ms slice assumed 60 fps, so on slow machines the world
    took a minute to appear), and `computeLight` skips sections whose
    palette has no light-relevant block — light rebuilds dropped from
    19.6 ms to ~7 ms per chunk and the world loads ~2.6× faster;
  - the debug overlay gained a perf line (fps / frame ms / mesh ms /
    queue length / render scale).
- **Bot/gateway backend:**
  - the gateway no longer encodes player/entity snapshots (12.5 Hz) while
    no browser is connected — drains still run so queues stay bounded;
  - `encode_chunk` re-uses each section's own palette packing
    (`Section::pack_words_u32`) instead of decoding all 4096 cells and
    re-packing them through a per-section HashMap;
  - the player/entity snapshot interval dropped from 80 ms to 40 ms —
    entity state latency halves for negligible bandwidth; the client
    interpolates the in-between frames;
  - chat lines are encoded only from the slowest connected client's
    cursor instead of re-encoding the whole 500-entry log on every pump
    tick (and not at all while no page is connected).
- **Browser reconnects skip the block-table decode.** The gateway re-sends
  the block table with every full sync; when the bytes are identical to the
  previous session's, the client keeps its existing state tables and meshes
  immediately instead of re-interning ~28k block states.  Verified by
  killing and restarting the gateway mid-session: the page resynced with
  the table arrays untouched.

### Added

- **Vanilla-look web viewer (round 3).** The browser renderer now mimics the
  game's lighting and atmosphere:
  - smooth per-vertex lighting with ambient occlusion and Minecraft's
    directional face shades (top 1.0, bottom 0.5, N-S 0.8, E-W 0.6), including
    the anisotropy-fixing quad flip, plus voxel sky/block light propagation
    with warm torch tints and emissive blocks (torches, glowstone, lava, …);
  - textured sun, moon (with the real 8-phase moon_phases atlas driven by the
    world age) and the drifting clouds.png layer at y=192, over a day/night
    sky with twilight horizon tint and stars; fog matches the daylight curve,
    and being inside water or lava switches to dense coloured fog;
  - first-person held block with the dig swing and view bobbing, block-break
    crack overlay (client-generated 10-stage strip), and per-entity light
    sampling so mobs are dark in caves and glow near torches;
  - `PlayerState.world_age` and `PlayerState.digging` (`Some((x, y, z,
    progress 0..1))`), forwarded in the `/state` JSON as `player.world_age`
    and `player.digging`.
- `tools/e2e/fake_gateway.py` + `tools/e2e/smoke_browser.py`: an offline
  browser smoke test — a small synthetic world (hills, pond, tree, torches,
  glass) served over the real `/ws` wire format, screenshotted by headless
  Chromium in day / night / underwater and checked for GL errors (`SMOKE OK`).

### Added

- **Containers and inventories.** The bot now tracks the full player
  inventory (window 0: crafting grid, armor, main inventory, hotbar, off-hand)
  and every container it opens (chest, furnace, crafting table…):
  - `PlayerState.inventory` (46 slots in the server's numbering) and
    `PlayerState.container` (`Container` with window id, menu, title, state id
    and slots);
  - events `ContainerOpened`, `ContainerUpdated`, `ContainerSlotChanged`,
    `ContainerClosed`;
  - commands `bot.click_container(window_id, slot, button, ClickMode)` —
    vanilla-click semantics (`Pickup`, `QuickMove` for shift-clicking across
    the window, `Swap`, `Clone`, `Throw`, `QuickCraft`, `PickupAll`) — and
    `bot.close_container()`;
  - the gateway reports the open container in the `/state` JSON
    (`player.container`).
- **Sneaking no longer walks off edges** (vanilla `maybeBackOffFromEdge`):
  while sneaking on the ground each axis of the move shrinks until its
  footprint still has ground within 0.6 below the feet, so a sneaking player
  stops at ledges and cannot sneak-step onto higher blocks.
- `menace-protocol`: `serverbound::click_container`, `serverbound::close_container`,
  `serverbound::slot_bytes`; `Packet::WindowItems` now carries the server's
  `state_id` (needed by `Click Container`).

### Fixed

- **Mobs were never sent to the client on the test server.** Paper skips
  SpawnEntity for mobs while `spawn-monsters`/`spawn-animals` are false. Those
  are now on, and natural spawning is stopped with `spawn-limits: 0` and
  `doMobSpawning false` (see `docs/minimal-server.md`).
- **Teleport into unloaded terrain made the player fall through the world**
  (position reached y=-210 and the server kicked it for moving too fast).
  Physics now holds still until the chunk under the player has arrived
  (`World::has_chunk_at`, `physics::tick`).
- Hotbar selector sized to the vanilla 48x48 sprite.

### Added

- `docs/controls.md`: full control reference (top-down and first-person).
- `docs/minimal-server.md` and `tools/minimal-server/`: reproducible setup for the
  flat, no-spawn Paper test server.
- Unit test `physics::tests::holds_still_without_loaded_chunk`.
- `tools/e2e/`: order, top-down, and packet-capture checks.

- **Top-down click control.**  Press `V` in the browser client to switch to a
  fixed-angle view above the player (mouse wheel zooms).  Left click:
  - on the ground or a wall: walk there (`Task::MoveTo`, A* over the bot's world:
    walks, one-block step-ups and drops of up to three blocks);
  - on a live mob or player: walk within reach and attack repeatedly (`Task::Attack`);
  - on a chest, barrel, furnace, lever, door, etc.: walk within reach and right-click
    it, which opens the container (`Task::Use`).
  Keyboard movement still works in this view and cancels the current order.
  Orders report progress through `state.player.task`, `task_detail`, `notice`.
- `bot.order(Task)` / `bot.cancel_order()` in `menace-bot`, and the gateway
  messages `{"t":"order","kind":"move"|"attack"|"use",...}` and `{"t":"cancel_order"}`.

### Fixed

- **`yaw_to` pointed the wrong way for targets with negative x.**  The forward
  vector is `(-sin yaw, cos yaw)`, but `yaw_to` used `atan2(dx, dz)`, so any
  `goto`/`look_at` towards -x walked the opposite way.
- **Update Section Blocks was decoded with the wrong layout.**  Vanilla sends one
  VarLong per change, `(state id << 12) | (x << 8 | z << 4 | y)`; the decoder read a
  separate state VarInt and swapped the axes, so multi-block edits (`/fill`,
  explosions, …) landed in the wrong places in the bot's world.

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
