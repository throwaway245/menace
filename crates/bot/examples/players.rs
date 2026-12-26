//! `players` — who else is on the server?
//!
//! ```text
//! cargo run -p menace-bot --example players -- 127.0.0.1:25565 Menace
//! ```
//!
//! The tab list (`Player Info Update`, 0x3A) is the only place a vanilla server
//! tells you about players you cannot see: it drives `snapshot.players` and the
//! `PlayerJoined` / `PlayerLeft` events.

use std::time::Duration;

use menace_bot::{Bot, BotConfig};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let address = args.next().unwrap_or_else(|| "127.0.0.1:25565".into());
    let username = args.next().unwrap_or_else(|| "Menace".into());

    let bot = Bot::connect(BotConfig {
        address: address.clone(),
        username: username.clone(),
        ..Default::default()
    })?;

    // The tab list arrives in the first few ticks after Join Game.
    std::thread::sleep(Duration::from_millis(1500));

    for event in bot.drain_events() {
        match event {
            menace_bot::Event::PlayerJoined(info) => {
                println!("join  {} (gamemode {})", info.name, info.gamemode)
            }
            menace_bot::Event::PlayerLeft(uuid) => println!("leave {uuid:032x}"),
            menace_bot::Event::Error(message) => println!("error {message}"),
            _ => {}
        }
    }

    let snapshot = bot.snapshot();
    let mut names: Vec<_> = snapshot
        .players
        .values()
        .map(|info| (info.name.clone(), info.gamemode, info.latency))
        .collect();
    names.sort();
    println!("{} player(s) on {}", names.len(), address);
    for (name, gamemode, latency) in &names {
        let me = if name.eq_ignore_ascii_case(&username) { " <- me" } else { "" };
        println!("  {name:<16} gamemode {gamemode}  {latency}ms{me}");
    }
    Ok(())
}
