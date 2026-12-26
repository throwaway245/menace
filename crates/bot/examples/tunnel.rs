//! `tunnel` — dig a corridor with the library API.
//!
//! ```text
//! cargo run -p menace-bot --example tunnel -- 127.0.0.1:25565 Menace 24
//!                                    ^server        ^name  ^length
//! ```
//!
//! Nothing here knows about the browser, the gateway or Minecraft's packet
//! layout: it is a normal Rust program that happens to control a player.
//!
//! The bot digs a 3-wide, 2-high slice one block ahead, walks into it, and
//! repeats. Walking only *after* the slice is clear matters: a server that sees
//! you inside a solid block pushes you back out.

use std::time::{Duration, Instant};

use menace_bot::{Bot, BotConfig, Vec3};

/// Wait until the player is within `tolerance` blocks of `(x, z)`, or give up.
fn walk_to(bot: &Bot, x: f64, z: f64, timeout: Duration) -> bool {
    bot.goto(x, z);
    let started = Instant::now();
    while started.elapsed() < timeout {
        let pos = bot.state().position;
        let target = Vec3::new(x, pos.y, z);
        if pos.horizontal_distance_to(target) < 0.9 {
            bot.clear_input();
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bot.clear_input();
    false
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let address = args.next().unwrap_or_else(|| "127.0.0.1:25565".into());
    let username = args.next().unwrap_or_else(|| "Menace".into());
    let length: i32 = args.next().and_then(|v| v.parse().ok()).unwrap_or(24);

    let bot = Bot::connect(BotConfig {
        address,
        username,
        ..Default::default()
    })?;

    println!("waiting for the world…");
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(20) {
        let state = bot.state();
        if state.has_position && bot.world().chunk_count() > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let (px, py, pz) = bot.state().position.block();
    println!(
        "digging {length} blocks of tunnel at y={py}, heading +Z from ({px}, {pz})"
    );
    bot.look(0.0, 0.0); // face +Z

    let mut walked = 0;
    for step in 1..=length {
        // ---- clear the next slice: 3 wide, 2 high, centred on our column
        for dy in 0..2 {
            for dx in -1..=1 {
                bot.break_block(px + dx, py + dy, pz + step);
                // one action per tick keeps the server happy
                std::thread::sleep(Duration::from_millis(60));
            }
        }

        // ---- then walk into it
        if walk_to(&bot, px as f64 + 0.5, (pz + step) as f64 + 0.5, Duration::from_secs(4)) {
            walked += 1;
        }
        if step % 8 == 0 {
            let state = bot.state();
            println!(
                "  step {step:3}: pos ({:.1}, {:.1}, {:.1})",
                state.position.x, state.position.y, state.position.z
            );
        }
    }

    let pos: Vec3 = bot.state().position;
    println!(
        "done at ({:.1}, {:.1}, {:.1}) — walked {walked}/{length} steps",
        pos.x, pos.y, pos.z
    );
    bot.say(format!("tunnel complete ({walked} blocks)"));
    std::thread::sleep(Duration::from_millis(300));
    bot.disconnect();
    Ok(())
}
