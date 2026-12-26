# Examples

The runnable examples live next to the code they demonstrate, so that each one can
`use` its own crate directly:

```bash
cargo run -p menace-bot --example smoke   -- 127.0.0.1:25565 Menace
cargo run -p menace-bot --example watch   -- 127.0.0.1:25565 Menace
cargo run -p menace-bot --example tunnel  -- 127.0.0.1:25565 Menace
cargo run -p menace-bot --example house   -- 127.0.0.1:25565 Menace
cargo run -p menace-bot --example inspect
cargo run -p menace-protocol --example ping       -- mc.example.net
cargo run -p menace-protocol --example chunkdump  -- 127.0.0.1:25565
cargo run -p menace-protocol --example chunkscan  -- 127.0.0.1:25565 Menace 5
```

| example | crate | what it shows |
| --- | --- | --- |
| `smoke` | bot | end-to-end self test: join → walk → dig → place → chat → snapshot |
| `watch` | bot | reacting to chat, joins, health and block edits; walks to whoever says "come" |
| `tunnel` | bot | digs a corridor and follows it |
| `house` | bot | builds a 7×7 hut from a small blueprint (creative mode) |
| `inspect` | bot | dumps the spawn column and section palettes (decoder debugging) |
| `walktest` | bot | holds forward and prints position/velocity each tick |
| `ping` | protocol | server list ping (status JSON) |
| `dump` | protocol | logs every packet during login |
| `chunkdump` | protocol | raw section headers of the first chunk |
| `decodechunk` | protocol | decodes the first chunk and prints the blocks around spawn |
| `chunkscan` | protocol | validates every chunk packet's framing/palette decode |

## Using the library from another project

`menace-bot` is a normal library crate; a program that wants a programmable client
only needs it:

```toml
# Cargo.toml
[dependencies]
menace-bot = { path = "../menace/crates/bot" }
```

```rust
// src/main.rs
use menace_bot::{Bot, BotConfig, Event};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bot = Bot::connect(BotConfig {
        address: "127.0.0.1:25565".into(),
        username: "LibraryBot".into(),
        ..Default::default()
    })?;

    bot.say("hello from a Rust program");
    bot.goto(32.0, 0.0);
    while let Some(event) = bot.next_event_timeout(std::time::Duration::from_millis(500)) {
        if let Event::Chat(chat) = event {
            println!("chat: {}", chat.plain);
        }
    }
    Ok(())
}
```
