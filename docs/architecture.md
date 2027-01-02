# Architecture

```
                    ┌────────────────────────── crates/menace ──────────────────────────┐
                    │  main()  →  Bot::connect(..)   +   gateway::serve(..)            │
                    └──────────────────────────────────────────────────────────────────┘
                                    │                          │
        ┌───────────────────────────┘                          └──────────────────────┐
        ▼                                                                             ▼
┌──────────────────┐   commands (channel)   ┌────────────────┐  JSON over WS   ┌──────────────┐
│  bot thread      │◄───────────────────────│  gateway       │────────────────►│  browser     │
│  crates/bot      │                        │  crates/gateway│◄────────────────│  web/        │
│                  │   events (channel)     │                │  input JSON     │  WebGL2      │
│  read → parse →  ├───────────────────────►│  HTTP + WS     │                 │              │
│  world + state   │                        │  fan-out       │                 │              │
│  tick @20 Hz     │                        └────────────────┘                 └──────────────┘
└────────┬─────────┘
         │ TCP, protocol 763
         ▼
   Minecraft server
```

The point of the split is that **the bot is the only thing that talks to Minecraft**, and the
browser is just a remote control + a viewer. Consequences: the same Rust API drives both, the
browser never needs protocol knowledge, and a bot can be scripted headlessly.

## Crates

| crate | responsibility |
| --- | --- |
| `menace-json` | tiny JSON value type: parse (for chat components and the Mojang status/API) and serialise (for the gateway). |
| `menace-nbt` | NBT decode/encode, both the named form (files) and the unnamed form, plus `i32`-prefixed network NBT. |
| `menace-protocol` | VarInt/BE primitives, packet framing, zlib, AES-CFB8, packet ids, packet structs, chunk/palette decoding. No I/O policy — just bytes. |
| `menace-world` | the client's copy of the world: `World` of `Section`s, the block-state registry (`BlockTable`: names, shapes, tints, collision boxes), `highest_block`, `is_solid`, DDA `raycast`. |
| `menace-auth` | the launcher chain for Microsoft accounts: device-code sign-in, Xbox Live → XSTS → Minecraft access token → profile, and the session-server join POST. |
| `menace-bot` | login + encryption + the Mojang session join, the packet loop, physics, digging/placing, chat, events, commands. The public library. |
| `menace-gateway` | a hand-written HTTP/1.1 server and RFC 6455 WebSocket server, world delta streaming, input decoding. |
| `menace` | the CLI: wires a bot to a gateway, serves `web/`, or runs a REPL. |

`crates/*/examples` hold the runnable demos; `tools/` holds the data generators whose output lives
in `assets/` and is embedded with `include_bytes!`.

## Threads inside `menace-bot`

A `Bot` is a handle onto one background thread plus two channels:

```
   your thread                     bot thread
   -----------                     ----------
   bot.set_input(..)  ──cmd_tx──►  handle commands
   bot.goto(x, z)                        │
   bot.say("hi")                         ▼
                                   read_packet()      (10 ms read slice)
                                         │
                                   parse → world/state updates
                                         │
                                   every 50 ms: tick_once()  ← physics, keep-alive,
                                         │                     dig completion, goto
   bot.next_event()   ◄──ev_tx──   send events
```

* Reads are non-blocking-ish: the socket has a 10 ms read timeout, and a timeout is not an error —
  it is the opportunity to run a physics tick. That keeps the tick rate at ~20 Hz regardless of
  how chatty the server is.
* The world and player state live behind `RwLock`s in `BotShared`; the bot thread takes write
  locks for the duration of one packet and your code reads snapshots. Nothing else writes.
* `Event` is a plain enum over an `mpsc` channel, so a consumer can block (`next_event`), poll
  (`poll_event`), or drain. `Event::Tick` is emitted only if you ask for it
  (`BotConfig { tick_events: true }`), otherwise it would flood the channel.

### Why the bot runs physics at all

A Minecraft server validates movement. If the client's position does not match what the server
thinks the world allows, the server answers with `Synchronize Player Position` and the player
teleports back — that is the "my bot won't walk" symptom. So the bot:

1. keeps an authoritative copy of every chunk it was sent (including the one it stands in — see
   `ready_to_move`; without it, it refuses to move rather than fall through the world),
2. runs vanilla's movement maths (see `physics.rs`) for gravity, drag, jumping, sneaking, flying,
3. sends a movement packet (position/rotation/on-ground, smallest sufficient variant) every tick, like vanilla,
4. treats every incoming `Synchronize Player Position` as truth and confirms its teleport id.

## Gateway: the browser wire format

One WebSocket at `/ws`, plus a tiny HTTP surface: `GET /` (the client), `GET /api/status`
(a small JSON snapshot: position, chunks, tick, clients, ping), `GET /api/block?x=&y=&z=` (one
block, read out of the bot's world — server truth, unlike the page's optimistic copy) and the
static files (`/app.js`, `/style.css`).

### Mouse input, and why it does not need pointer lock

The page uses pointer lock when the browser grants it, and falls back to "hold a button and drag"
when it does not: a sandboxed `<iframe>` (which is how most people first see the page) refuses
pointer lock outright, and a request that is refused must not cost you the ability to look around.
Clicks always dig/place, whether or not the pointer is captured. When the mouse is aiming, the
local view wins over the yaw in the state snapshot for a few hundred milliseconds, so the server
cannot snap the camera back mid-drag.

Two URL flags exist for automated tests, because headless Chromium hangs its renderer on a
pointer-lock request (the page then looks frozen to the driver) and a software GL stack cannot
mesh a whole world in a useful amount of time:

| flag | effect |
| --- | --- |
| `?nolock=1` | never request pointer lock; the drag fallback is the only aim path |
| `?mesh=0` | skip meshing entirely; world data still arrives, so dig/place/raycast still work |

### Server → browser

Binary frames are world data; text frames are JSON.

**Block table** (`0x10`, sent once on connect)

```
u16 name_count
  (u16 len, utf8 name) * name_count
u32 state_count
  u16 name_id, u8 shape, u8 flags, u16 props      * state_count
u8 rgba[4] * name_count                           // byte 3 is the biome-tint flag
```

`shape`: 0 cube, 1 cross, 2 slab, 3 stairs, 4 fence, 5 pane, 6 liquid, 7 lantern, 8 carpet,
9 small (torch/flower). `flags`: `1` opaque, `2` solid, `4` cutout, `8` water, `16` full bright.
`props` packs facing/top-half/axis/level so the client can orient shapes.

**Chunk** (`0x01`)

```
i32 cx, i32 cz, u8 section_count
per section: i8 y (absolute section Y), u16 palette_len,
             u16 packed[palette_len],   // (name_id, state_id) pairs; index = local palette id
             u8 bits, u32 word_count, u32[word_count]
```

Words are the section's blocks packed exactly like the protocol's paletted container
(`bits` bits per entry, no straddling, index `(y<<8)|(z<<4)|x`), so the browser expands them with
the same loop it would use for a mesh — one pass, no allocations per block.

**Block edits** (`0x02`) `u32 n, (i32 x, i16 y, i32 z, u16 state) * n`; **unload** (`0x03`).

**JSON**: `{"t":"hello", username, server, dimension, min_y, height, version}`,
`{"t":"state", tick, ping, connected, player:{pos,eye,yaw,pitch,health,food,gamemode,flying,
time,world_age,digging:[x,y,z,progress]|null,hotbar[],…}, entities:[…],
container:{window_id,menu,title,slots[]} (while a container is open)}`,
`{"t":"chat", seq, text, component}`, `{"t":"event", kind, detail}`.

### Browser → server

JSON commands, applied as bot commands:

```json
{"t":"input","forward":1,"strafe":0,"jump":false,"sneak":false,"sprint":true,"yaw":90,"pitch":0}
{"t":"look","yaw":0,"pitch":0}
{"t":"break","x":1,"y":64,"z":1}
{"t":"place","x":1,"y":63,"z":1,"face":"top","item":1}
{"t":"chat","message":"hello"}   // "text" is accepted as an alias
{"t":"slot","slot":3}
{"t":"give","item":"minecraft:stone","count":64}
{"t":"goto","x":100,"z":-40}
{"t":"fly","on":true}
{"t":"attack","id":42}
{"t":"order","kind":"move","x":10,"y":64,"z":-3}     // top-down click orders:
{"t":"order","kind":"attack","id":42}                 //   walk to, hit, or use
{"t":"order","kind":"use","x":10,"y":64,"z":-3}
{"t":"cancel_order"}
{"t":"respawn"}
{"t":"disconnect"}
```

Input is *stateful* (held keys), so the page sends an `input` message only when the key set or the
look direction changes, not per frame. The bot integrates it at 20 Hz.

## The browser client (`web/`)

* `app.js` is one file, no build step, no dependencies.
* **Chunk keys are numbers** (`cx * 33554432 + cz`) — the first version used `"cx,cz"` strings and
  the per-frame split/map churn was enough to stall the main thread on real terrain.
* `STATE` is a set of flat typed arrays built once from the block table (`buildStateTables()`):
  shape, opacity, tinted RGB per face, and per-state box lists. The mesher only does table
  lookups.
* `Geo` writes 9 floats per vertex (`x y z, nx ny nz, r g b`) into pre-sized `Float32Array`s, and
  allocates nothing. Faces are emitted in `[0,1,2,0,2,3]` order, skipping vertices the box does
  not have (slabs, stairs, panes…).
* Meshing is queued per chunk, sorted by distance to the player, and drained under a time budget
  per frame (8 ms) — nearby chunks appear first and a single expensive chunk cannot stall the
  frame.
* **The mesh window follows the render distance, not the server.** The server keeps sending chunks
  it thinks we might want; meshing all of them costs both time and GPU memory, and on a software
  renderer that is the entire frame budget. Chunks inside `renderDistance + 1` are meshed (the
  extra ring means the far edge is not a hole), meshes well outside are evicted, and crossing a
  chunk border re-centres the window and re-queues what just came into range.
* Rendering: one `drawElements` per section mesh, frustum culling per chunk, a per-face shade
  factor baked into vertex colours, and a procedural grain term so large flat surfaces are not
  perfectly uniform. Sky is a separate full-screen program with a vertical gradient.
* Everything the page needs arrives over the WebSocket; there are no fetches at runtime beyond
  `/static/` files.

## Debugging switches

| switch | effect |
| --- | --- |
| `MENACE_DEBUG=1` | watchdog thread: prints loop stage / lock waits when the bot stalls |
| `MENACE_TRACE=1` | per-stage trace of the packet loop |
| `?rd=4`, `?fov=80`, `?auto=1`, `?mesh=0`, `?draw=0` | browser client knobs (render distance, FOV, skip intro, meshing off, drawing off) |
| `window.__noDraw`, `window.__noMesh`, `window.__drawError` | pause drawing / meshing, read the last render exception |

The `?mesh=0` / `?draw=0` pair is how the mesher was profiled separately from the GPU: with the
renderer disabled the page still reports chunk and queue counts, which is enough to tell "the
mesher is slow" apart from "the driver is slow".
