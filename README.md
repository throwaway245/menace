# Menace

A Minecraft Java Edition client in Rust — one binary that joins real servers,
renders the world in a browser, and can be driven programmatically from Rust.

```
                ┌────────────────────────────── crates/menace (CLI) ──────────────────────────────┐
                │                                                                                 │
  Minecraft     │   crates/bot                 crates/gateway                    browser          │
  server  ◄─────┼──► login, encryption,   ───►  HTTP + WebSocket,      ───►    WebGL2 client     │
  (protocol     │    packet loop, physics,     streams chunks/edits,             (web/)           │
   763)         │    world, chat, events       receives input                                    │
                │                                                                                 │
                └─────────────────────────────────────────────────────────────────────────────────┘
```

Almost everything is written from scratch: the packet codec (VarInt, framing,
zlib, AES-CFB8), NBT, the chunk/palette decoder, world storage, the physics the
client has to run locally so the server accepts your movement, the HTTP server,
the WebSocket server, the WebGL renderer and the mesher. The only external dependencies
are `flate2` (zlib), `aes`, `rsa`, `sha1` and `ureq` (the HTTP client used for
online-mode sign-in; it pulls in `rustls` for TLS).

---

## Status

Works today, against a vanilla **1.20.1 (protocol 763)** server:

* offline-mode login, compression, AES/CFB8 encryption handshake with RSA key exchange
* Microsoft/Xbox online login — zero-config device-code sign-in (built-in public
  client id; `--client-id` overrides it with your own approved app), Xbox Live →
  XSTS → Minecraft profile, the Mojang session join, then the encrypted login
* chunk data + light + block entities, palette decoding, world storage
* movement (walk / sprint / sneak / jump / fly), server-side position corrections
* digging (survival break times *and* creative instant break), placing, hotbar, creative inventory
* inventories and containers: the full player inventory (armor, crafting grid, main, hotbar,
  off-hand) plus every opened chest/furnace/crafting table, with vanilla-style container clicks
  (`click_container` with `ClickMode::Pickup`/`QuickMove`/`Swap`/…)
* chat, player list, entity spawn/move, health, deaths, respawn, world time
* a browser client: WebGL2 renderer with sky/clouds/stars, exact box-UV entity
  models & animations, XP bar with centered level, mouse-look, WASD,
  dig/place, first-person attack/interact/use, a player inventory screen (`E`),
  the held-item name above the hotbar, chat, hotbar, block palette
* local asset extractor (`tools/build_entity_assets.py`) to pull real 1.20.1
  entity & armor textures from a user-supplied client jar into gitignored
  `web/assets/entity/` and `web/assets/armor/`
* a Rust library (`menace-bot`) with events and commands, plus a headless REPL in the CLI

Not implemented (yet): other protocol versions, block *textures* (colours are derived from
the vanilla texture averages plus biome tints), entity models/animation, sounds,
and redstone-level prediction.

---

## Quick start

```bash
# 1. build
cargo build --release

# 2. join a server and serve the browser client on http://localhost:8080
cargo run --release -p menace -- --server play.example.net:25565 --username Steve

# 3. open the printed URL, click "play", and use it like Minecraft
#    (W A S D, space, shift, ctrl, mouse to look, left click dig, right click place,
#     1-9 hotbar, T chat, F fly, Esc release the mouse)
```

Point it at your own test server, e.g. a vanilla 1.20.1 server with
`online-mode=false`:

```bash
java -jar server.jar --nogui          # in one terminal
cargo run -p menace -- --server 127.0.0.1:25565 --username Menace
```

### Lightweight Paper test server

For local testing and automated runs, `tools/minimal-server/` can set up and
launch a minimal **Paper 1.20.1** server automatically (flat world,
`online-mode=false`, op'd `Menace`, no structures, and gamerules that disable
mob/patrol/trader/insomnia spawning, freeze time at noon, stop weather, and
turn off drops):

```bash
# 1. prepare the server directory (flat world, offline mode, minimal settings)
tools/minimal-server/setup.sh /tmp/mcserver /path/to/paper-1.20.1-196.jar

# 2. start it (reads console commands from /tmp/mcserver/cmd.txt)
tools/minimal-server/run.sh /tmp/mcserver

# 3. once it prints "Done", apply the lightweight gamerules
cat tools/minimal-server/gamerules.txt >> /tmp/mcserver/cmd.txt

# 4. connect Menace
cargo run -p menace -- --server 127.0.0.1:25565 --username Menace
```

See [`docs/minimal-server.md`](docs/minimal-server.md) for details on the
settings and gamerules.

### Microsoft online mode

Zero-config: clone, build, and sign in with a real Microsoft account — no app
registration, nothing to configure:

```bash
cargo run --release -p menace -- --online --server play.example.net:25565
```

It signs you in with the OAuth 2.0 **device-code flow**: the CLI prints a URL and a
short code, you sign in from any browser (a consumer Microsoft account — the
`XboxLive.signin` scope rejects work/school accounts), and the CLI polls for the result.
No redirect URI, no client secret and no local web server are needed.

With nothing configured, `--online` uses a **built-in public client id** —
Prism Launcher's published Entra ID app id
(`c36a9fb6-4f2a-41ff-90bd-ae7cc92031eb`, see `menace_auth::DEFAULT_CLIENT_ID`).
A client id for a public client is a public identifier, not a secret; the app
sits in the Microsoft Accounts tenant with device-code flow enabled and is
used against the Minecraft API in production, so it is not stuck behind the
Mojang review that blocks newly registered apps. Two consequences: Microsoft's
sign-in page names that registered app ("Prism Launcher" — the CLI notes this
when the built-in id is in effect), and if the id is ever revoked the device-code
request fails with `AADSTS700016` and menace points you at the override below.
(The often-copied legacy launcher id `00000000402b5328` does **not** work here:
it belongs to the retired Live SDK flow on `login.live.com` and is not found in
the Azure AD directory — also `AADSTS700016`.)

To use your **own** approved Entra ID app instead, pass it as `--client-id <APP-ID>`,
set `MENACE_CLIENT_ID=<APP-ID>`, or put `{"client_id": "<APP-ID>"}` in
`~/.config/menace/config.json` (first match wins; the session file records which
app issued its refresh token, so switching apps just means one fresh sign-in).
Registering your own (about 5 minutes): create an app registration with
**Personal Microsoft accounts only**, set **Allow public client flows: Yes** under
Authentication → Advanced settings (no redirect URI or client secret needed), and —
for apps created **after May 2023** — get Mojang's Minecraft API approval via
https://aka.ms/mce-reviewappid before the Minecraft API will work. Full details in
[`docs/auth.md`](docs/auth.md).

The full sign-in chain and the exact wire format are documented in
`docs/protocol.md`, `docs/architecture.md` and `docs/auth.md`.

**Sign in once, then stay signed in:** the refresh token is saved to
`~/.cache/menace/session.json` (mode 0600) and later runs renew the session
silently — no browser round trip. `--fresh-signin` forces a new device-code
sign-in; `--logout` deletes the saved session.

**Playing on lobby servers (Hypixel & friends):** join with
`menace --online --server hypixel.net`, open the browser UI, and either type
commands (`T`, e.g. `/play arcade_dropper`) or select the compass slot and
press `H` to open the game menu — it appears as a clickable container panel,
so minigames can be joined without leaving the browser. Or automate the first
command with `--join "play arcade_dropper"`. The full walkthrough lives in
`docs/auth.md`.

**Tokens on disk:** only the refresh token is persisted (the session file
above); the short-lived access token stays in memory and the session-join
POST happens inside the Encryption Request handler.

Headless (no browser, REPL on stdin):

```bash
cargo run -p menace -- --headless --server 127.0.0.1:25565
> status
> say hello
> goto 100 200
> dig 12 -60 4
> place 12 -61 4 top
```

`--help` lists every flag. `MENACE_DEBUG=1` prints a thread/lock watchdog once a
second-ish while the client runs — useful when something looks stuck.

### Browser client details

* **top-down view**: press `V` to switch. Left click walks to a spot, attacks a mob
  you click, or walks up to and right-clicks a chest (or other container/lever/door)
  you click. The bot paths around walls with A*; keyboard movement cancels an order.
* **first person**: left click attacks the mob under the crosshair (else digs,
  else swings), right click interacts with an entity / uses the held item on
  the aimed block / uses it in air (eat, bow, compass menus...). `E` opens the
  player inventory (click / right-click / shift-click / 1–9 swap / `Q` throw),
  `Q` drops the held item, and the held item's name shows above the hotbar.
* render distance is adjustable in the URL: `http://localhost:8080/?rd=6`
  (lower it on slow GPUs; `&auto=1` skips the intro overlay, `&fov=80` changes FOV)
* the palette strip above the hotbar fills hotbar slots with creative items —
  click a swatch, then right-click in the world to place
* `GET /api/status` returns a small JSON snapshot (position, chunks, ping, clients)
* `GET /api/block?x=0&y=64&z=0` returns one block from the bot's own world, which is how the
  tests check a dig or a place actually reached the server
* if the browser refuses pointer lock (embedded previews do), hold a mouse button and drag to
  look around — clicks still dig and place
* **real entity & armor textures**: run `python3 tools/build_entity_assets.py /path/to/1.20.1.jar`
  to extract official 1.20.1 entity skins (steve, zombie, skeleton, creeper, pig, cow, etc.)
  and armor layers into `web/assets/entity/` and `web/assets/armor/` (gitignored). The gateway
  serves them from disk automatically when present.

---

## Using it as a library

`menace-bot` is a normal Rust library: you get a background packet loop, an
event stream, and commands.

```rust
use menace_bot::{Bot, BotConfig, Event};

let bot = Bot::connect(BotConfig {
    address: "127.0.0.1:25565".into(),
    username: "Menace".into(),
    ..Default::default()
})?;

loop {
    if let Some(Event::Chat(entry)) = bot.next_event_timeout(std::time::Duration::from_millis(250)) {
        println!("[chat] {}", entry.plain);
        if entry.plain.contains("come") {
            bot.goto(100.0, -40.0);      // walks there, jumping over obstacles
        }
    }
}
```

Ready-made examples (each takes `-- server username`):

| example | what it shows |
| --- | --- |
| `cargo run -p menace-bot --example watch` | event stream: chat, joins, health, block edits, follow commands |
| `cargo run -p menace-bot --example tunnel` | dig a 3×2 corridor, walking forward as it opens |
| `cargo run -p menace-bot --example house` | build a hut from a blueprint using creative-mode placement |
| `cargo run -p menace-bot --example smoke` | end-to-end self-test: join, walk, dig, place, chat, snapshot |
| `cargo run -p menace-bot --example players` | read the tab list: who is on the server, gamemode, ping |
| `cargo run -p menace-bot --example inspect` | dump the spawn column and chunk sections (decoder debugging) |

See [`docs/library.md`](docs/library.md) for the full API tour.

---

## Repository layout

```
crates/json       JSON parse/serialise (chat components, status, gateway messages)
crates/nbt        NBT decoder/encoder, including network VarInt-prefixed NBT
crates/protocol   VarInt, packet framing, zlib, AES-CFB8, all packet structs
crates/world      block registry (generated from the vanilla data generator),
                  chunk storage, collision boxes, DDA raycast
crates/bot        login, packet loop, physics, events, the Bot API
crates/gateway    HTTP server, WebSocket server, world streaming to browsers
crates/menace     the CLI (browser UI or headless REPL)
web/              the browser client: HTML, CSS, WebGL2 renderer + mesher
tools/            data generators (block registry, packet ids) and their inputs,
                  research probes (tools/research/) and the viewer capture script
assets/           generated block/packet data that the crates embed
docs/             protocol notes, architecture, library guide
CHANGELOG.md      release notes
```

## Local test server

`tools/paper-test-server/start.sh` runs a lightweight Paper 1.20.1 server: flat world,
no mob or animal spawning, day/night cycle on, RCON enabled. `DEMO=1` also summons
armored test mobs. See [`tools/paper-test-server/README.md`](tools/paper-test-server/README.md).

## Tests

```bash
cargo test --workspace          # unit tests + doc tests, no server needed
cargo run -p menace-protocol --example ping -- 127.0.0.1:25565   # server list ping
cargo run -p menace-bot --example smoke -- 127.0.0.1:25565       # full client smoke test
```

The smoke test joins a real server, waits for the spawn chunk, walks, digs a
block, places one, sends a chat message and waits for the echo, then prints a
snapshot. It is written to be safe to re-run against the same world.

## Screenshot

![the browser client](docs/screenshot.png)

*The WebGL2 client on a vanilla 1.20.1 world showing entities (zombie and
skeleton), water pool, oak planks, glass, cobblestone, oak door, pinpoint
stars, XP bar with centered green level, hearts, hunger, hotbar, and crosshair.
Captured through headless Chromium with SwiftShader WebGL2.*

![the block under the crosshair, outlined](docs/outline.png)

*Same client, aimed down: the block under the crosshair is outlined, the debug
overlay names it (`looking at grass_block9 @ -4 69 3`), and the last line is the
tab list — `online 1: Menace` — decoded from Player Info Update.*

![Knight Network lobby: NPC plaza with skinned NPCs on rank pads](docs/screenshot-knight-npcs.png)

*Live on a third-party network (Knight Network, backend 1.21.11 negotiated down
to 1.20.1 via ViaVersion): the lobby's NPC plaza — skinned NPCs standing on
their rank pads, stone-brick terrain, hedges, glowing lanterns, and the server
chat decoded into the HUD.*

![Knight Network lobby: spawn plaza from above the crowd](docs/screenshot-knight-plaza.png)

*Same live session, wider view from spawn: the bot cluster on its podium,
a decorated Christmas tree, medieval buildings, castle towers, a floating
island and snow. Rendering this world at all took the Join Game dimension-bounds
fix: a dimension type missing from the (translated) registry codec now falls
back to vanilla-overworld −64..320 instead of 0..256, which had shifted every
chunk lookup by 64 blocks and decoded the entire world as air.*

Both third-party captures were taken with `tools/capture.py`, which drives the
viewer through headless Chromium and documents the pose/lighting overrides that
make foreign-server screenshots work (degrees-not-radians camera, held-item
view model, entity light).

---

## How it works (short version)

* **Login**: handshake → status/login → (set compression) → (encryption request:
  RSA-encrypt the shared secret, AES-128-CFB8 from then on) → login success →
  configuration-less 1.20.1 play state. Every byte of every packet is encrypted
  from the server's encryption response onwards.
* **World**: `Chunk Data and Update Light` is decoded into sections with
  paletted containers; the bot keeps an authoritative copy of every chunk it has
  been sent, because movement and collision are validated server-side and a
  client that disagrees gets corrected.
* **Physics**: 20 ticks/s of vanilla movement (gravity 0.08, drag 0.98,
  walk 0.2158 / sprint 0.2806 / sneak 0.0655 blocks per tick, 0.6 step-up,
  0.6×1.8 hitbox) with swept AABB collision
  against the local world, plus the "don't move until the chunk you stand in has
  arrived" rule. Break times are held the way vanilla expects, otherwise the
  server silently rejects `Finish digging`.
* **Browser**: the gateway keeps one source of truth (the bot's world) and
  streams *deltas* — new chunks, block edits, chat, player/entity snapshots —
  over a single WebSocket. The page turns chunks into meshes (culled faces,
  baked per-face shading, per-texel procedural grain), and sends input back as
  JSON, which the bot applies as commands. See `docs/architecture.md` for the
  wire format.

Deeper notes: [`docs/protocol.md`](docs/protocol.md),
[`docs/architecture.md`](docs/architecture.md),
[`docs/library.md`](docs/library.md).

## Development

```bash
cargo test --workspace          # unit tests + doc tests, no server needed
cargo build --release           # self-contained binary (assets embedded)
```

* CI (`.github/workflows/ci.yml`) builds the workspace, runs the tests and a
  release build, and trips on any `unsafe` (the codebase is `#![forbid(unsafe_code)]`).
* `CHANGELOG.md` tracks user-facing changes; version is workspace-wide (`0.2.0`).
* `#![forbid(unsafe_code)]` is set in every crate.  Keep it that way.
* `MENACE_DEBUG=1` prints a watchdog once a second while a bot runs; `MENACE_TRACE=1`
  prints the packet stage of the loop.

## License

MIT OR Apache-2.0. Not affiliated with Mojang or Microsoft.

## Recent Improvements

### Web Interface Fixes
- **Movement**: Fixed WASD input handling - movement now works correctly
- **Hand rendering**: Fixed first-person hand to show items and empty hands properly (no more black blocks)
- **Gamemode**: Block breaking now respects survival vs creative mode (no more instant break in survival)
- **Optimistic updates**: Only remove blocks instantly in creative mode to prevent desync
- **Break guard**: Prevented repeated break commands from resetting dig timer

### Protocol Enhancements
Added 12 new packet handlers for better entity/world interaction:
- **SetHeadRotation (0x42)** - Independent head rotation for mobs
- **EntityEvent (0x1C)** - Death/hurt/animation events
- **ChangeDifficulty (0x0C)** - Server difficulty changes
- **Explosion (0x1D)** - Explosion knockback and block destruction
- **SetEntityMetadata (0x52)** - Entity metadata handling
- **ChunkBiomes (0x0D)** - Biome data parsing
- **PickupItem (0x67)** - Item collection animations
- **Entity Animation (0x04)** - Arm swinging, critical hits, damage effects
- **Set Block Destroy Stage (0x07)** - Crack overlay on blocks being broken by entities
- **World Event (0x25)** - Global events like dispenser dispenses, ghast sounds, particles
- **Entity Sound Effect (0x61)** - Sounds played at entity locations
- **Sound Effect (0x62)** - Sounds played at fixed coordinates

These handlers consume packet data correctly, preventing parser desync and ensuring the bot stays in sync with the server's world state.

### REPL Enhancements
Added comprehensive command suite for bot control and debugging:

**Movement:**
- `forward`, `back`, `left`, `right`, `jump`, `sprint`, `stop_sprint`
- `look <yaw> <pitch>` - Set bot's look direction
- `tp <x> <y> <z>` - Teleport to coordinates (requires creative/op)

**Actions:**
- `dig <x> <y> <z>` - Dig a block
- `place <x> <y> <z> <face>` - Place a block
- `attack <entity_id>` - Attack an entity
- `use` - Use item in hand
- `respawn` - Respawn after death
- `slot <0-8>` - Select hotbar slot
- `swap_hand` - Swap main/off hand items

**Information:**
- `status` - Show basic bot status
- `pos` - Detailed position info (coordinates, block, chunk, rotation)
- `players` - List all online players with gamemode and latency
- `entities` - List nearby entities sorted by distance
- `inv` - Inventory display with named armor slots and hotbar
- `time` - Show world time in human-readable format (day HH:MM)
- `weather` - Show current weather conditions
- `health` - Show health, food, saturation, and XP level
- `dimension` - Show dimension and spawn point
- `biome` - Show current biome
- `velocity` - Show velocity and movement state
- `look` - Show what block the bot is looking at
- `abilities` - Show gamemode abilities and permissions
- `compass` - Show facing direction (N/S/E/W)
- `block` - Show block information at feet/head level
- `chunk` - Show current chunk information
- `spawn` - Show spawn point location and distance
- `stats` - Comprehensive bot and world statistics
- `help` - Display all available commands

**Communication:**
- `say <message>` - Send chat message
- `/<command>` - Run server command (e.g., /gamemode creative)

**Utility:**
- `clear` - Clear REPL screen
- `version` - Show bot version
- `stop` - Disconnect and exit

### Web Client Improvements
- Enhanced debug overlay with more information (gamemode name, XP level, world time, block coordinates)
- Improved error messages with clearer troubleshooting steps
- Better visual feedback for entity breaking animations
- More informative status displays

### Bug Fixes
- **on_ground misread**: Fixed incorrect interpretation of teleport flags (bit 0 is X-relative, not on_ground)
- **Game Event handling**: Now properly handles game event 3 (change game mode) to sync gamemode changes
- **Player Abilities**: Creative mode bit now reflected in gamemode state
- **Respawn packet**: Fixed parsing to handle all 1.20.1 fields correctly
