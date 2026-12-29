# Using `menace-bot` as a library

`menace-bot` is the whole client as a library: connect, read the world, walk, dig, place, chat, and
react to events. Add it to a project with a path dependency:

```toml
[dependencies]
menace-bot = { path = "crates/bot" }
```

(Inside this workspace you can just `cargo run -p menace-bot --example watch -- SERVER NAME`.)

## Connecting

```rust
use menace_bot::{Bot, BotConfig};

let bot = Bot::connect(BotConfig {
    address: "mc.example.net:25565".into(),   // "host" also works, port defaults to 25565
    username: "Menace".into(),
    view_distance: 8,                         // chunks; the server clamps it
    ..Default::default()
})?;
```

`connect` returns as soon as the login succeeds; the play state (position, world) fills in on the
background thread. `Bot::connect` fails fast on a refused connection, a version mismatch, or a
server-side disconnect reason.

The handle is cheap to clone-share (`Bot` is `Send + Sync`); commands and events go through
channels.

| method | meaning |
| --- | --- |
| `state() -> PlayerState` | a copy of the current player state (position, yaw, health, hotbar, …) |
| `world() -> RwLockReadGuard<World>` | the client's copy of the world (`get_block`, `highest_block`, `is_solid`, `raycast`, `chunks`) |
| `snapshot() -> Snapshot` | state + entities + players in one consistent read |
| `tick() -> u64`, `latency_ms() -> i32`, `is_connected() -> bool` | liveness |

### Who else is here

`snapshot.players` is the tab list, keyed by UUID: `name`, `gamemode`, `latency`, `listed`,
`display_name`. It is filled from `Player Info Update` (0x3A), the same packet the vanilla client
uses, so it also works on servers where you never see the other players. New arrivals show up as
`Event::PlayerJoined`, departures as `Event::PlayerLeft(uuid)`.

```rust
for info in bot.snapshot().players.values() {
    println!("{} ({} ms, gamemode {})", info.name, info.latency, info.gamemode);
}
```

The `players` example does exactly this; `watch` uses the same data to walk to whoever asks.

## Moving

```rust
bot.set_input(Input { forward: 1.0, sprint: true, ..Default::default() });  // hold W
bot.clear_input();
bot.look(90.0, 0.0);                 // absolute yaw/pitch in degrees (0 = +Z, pitch + = down)
bot.look_at(10.0, 65.0, 20.0);       // face a point
bot.jump();
bot.set_flying(true);                // creative only; tells the server, not just the physics
bot.goto(120.0, -40.0);              // walk to a column: steers, jumps obstacles, stops within 0.6
```

`Input` is *stateful* — the bot integrates whatever is set each tick, exactly like held keys.
`goto` is a convenience that overwrites `forward`/`yaw`/`jump` each tick; let it finish (or send
`clear_input`) before sending your own input again.

## Blocks

```rust
use menace_bot::Face;

let (x, y, z) = bot.state().position.block();
let mut world = bot.world();
let ground = world.highest_block(x, z);           // Option<i32>
let solid  = world.is_solid(x, ground.unwrap_or(y) - 1, z);
let hit    = world.raycast(origin, direction, 5.0);  // Option<(hit block, face, pos)>
drop(world);

bot.break_block(x, y - 1, z);                     // survival: waits out the break time
bot.place_block(x, y - 1, z, Face::Top);          // needs the item in the held slot
bot.swing();
bot.attack(entity_id);
```

In creative mode items do not exist until you give them to yourself:

```rust
bot.creative_slot(0, "minecraft:stone", 64);      // put stone in hotbar slot 0
bot.set_held_slot(0);
bot.place_block(x, y + 1, z, Face::Top);
```

`break_block`/`place_block` are fire-and-forget from your side: the work happens on the bot thread
and the resulting `Event::BlockChanged` tells you what the server did. `Face` is
`Bottom`/`Top`/`North`/`South`/`West`/`East`.

## Inventories and containers

The bot mirrors what the server says about the player's own inventory and about any container it
opens (right-clicking a chest — for example with the `Task::Use` order):

```rust
// the player inventory (window 0) in the server's slot numbering:
// 0 crafting result, 1-4 crafting grid, 5-8 armor, 9-35 main, 36-44 hotbar, 45 off-hand
for (slot, stack) in bot.inventory().iter().enumerate() {
    if !stack.is_empty() {
        println!("slot {slot}: item {} x{}", stack.item_id, stack.count);
    }
}

// walk to a chest and use it (opens the window), then read it:
bot.order(Task::Use { x, y, z });
// ...wait for Event::ContainerOpened { window_id, title, .. }
if let Some(container) = bot.container() {
    println!("{}: {} slots", container.title, container.slots.len());
    println!("contains {} cobblestone", container.count_of(4 /* cobblestone item id */));

    // shift-click the first item across into/out of the chest, vanilla-style
    if let Some((slot, _)) = container.find(4) {
        bot.click_container(container.window_id, slot as i16, 1, ClickMode::QuickMove);
    }
    bot.close_container();
}
```

Events keep you current: `ContainerOpened` (window opened), `ContainerUpdated` (full content
arrived), `ContainerSlotChanged` (one slot changed) and `ContainerClosed`. `ClickMode::Pickup`
with button 0 picks a stack onto the cursor, button 1 takes half; `ClickMode::Throw` drops items;
`ClickMode::Swap` presses with a hotbar number (button = 0–8).

## Chat and commands

```rust
bot.say("hello");
bot.perform("gamemode creative");   // runs with a leading slash, i.e. a server command
```

Replies arrive as `Event::Chat(ChatEntry { plain, component, overlay, .. })`.

## Events

```rust
use std::time::Duration;
use menace_bot::Event;

while let Some(event) = bot.next_event_timeout(Duration::from_millis(100)) {
    match event {
        Event::Chat(chat)              => println!("[chat] {}", chat.plain),
        Event::PlayerJoined(info)      => println!("+ {}", info.name),
        Event::HealthChanged { health, food } => println!("{health}hp {food} food"),
        Event::BlockChanged(change)    => println!("block {:?} → state {}", (change.x, change.y, change.z), change.state),
        Event::ChunkLoaded { x, z }    => { /* new terrain to look at */ }
        Event::Died { message }        => { /* respawn */ bot.respawn(); }
        Event::Disconnected { reason } => { eprintln!("kicked: {reason}"); break; }
        _ => {}
    }
}
```

`next_event` blocks, `next_event_timeout` waits, `poll_event` returns immediately and
`drain_events` takes everything queued. The full list is in `crates/bot/src/events.rs`;
`Event::Tick` is only sent when `BotConfig::tick_events` is on (it is a 20 Hz firehose).

## Snapshots and streaming

For anything that renders or forwards the world (this is what the gateway does), the incremental
API is the useful one:

```rust
let new_chunks   = bot.take_dirty_chunks();     // (cx, cz) that changed since last call
let block_edits  = bot.take_block_changes();    // single blocks, including our own edits
let snapshot     = bot.snapshot();              // player + entities, cheap
```

Each `take_*` drains what accumulated, so one consumer per bot; the gateway is that consumer when
you run the CLI.

## Physics knobs

`menace_bot::physics` exposes the numbers vanilla uses (`GRAVITY`, `DRAG`, walk/sprint/sneak/fly
speeds, `eye_height`) plus `look_vector(yaw, pitch)` and `yaw_to(from, to)`, so a program can aim
the same way the bot does. `TICK_MS` is 50; the loop keeps ~20 ticks/s.

## Notes and limits

* `Auth::Microsoft` (via `menace-auth`) does the full launcher chain — device-code sign-in,
  Xbox Live, XSTS, Minecraft profile and the session-server join — before the login handshake.
  The access token is passed through `Auth::Microsoft` and the join POST happens inside the
  Encryption Request handling. Offline mode (`Auth::Offline`) is unchanged and skips all of it.
* 1.20.1 / protocol 763 only. The packet ids and the chunk format are version specific.
* Light data and block entities are parsed only best-effort; see `docs/protocol.md` for why that is
  deliberate (a client that refuses a chunk freezes).
* A `Bot` owns one thread; if you need many bots, make many `Bot`s. Dropping the handle asks the
  thread to disconnect.
