//! `house` — build a small hut from a text blueprint.
//!
//! ```text
//! cargo run -p menace-bot --example house -- 127.0.0.1:25565 Menace
//! ```
//!
//! Shows the creative-mode side of the library: fill the hotbar with the
//! materials we need, then place blocks face by face.  Every placement goes
//! through the real `Use Item On` packet, so the server validates reach and
//! collision exactly as it would for a human player.

use std::time::Duration;

use menace_bot::{Bot, BotConfig, Face};

/// The hut: a hollow 5×4×5 box of oak planks with a stone floor, glass windows
/// and a doorway on the +Z side.
fn blueprint() -> Vec<(i32, i32, i32, &'static str)> {
    const W: i32 = 5;
    const H: i32 = 4;
    const D: i32 = 5;
    let mut blocks = Vec::new();

    for x in 0..W {
        for z in 0..D {
            blocks.push((x, 0, z, "stone")); // floor
            blocks.push((x, H, z, "oak_planks")); // roof
        }
    }
    for y in 1..H {
        for x in 0..W {
            for z in 0..D {
                let edge = x == 0 || x == W - 1 || z == 0 || z == D - 1;
                if !edge {
                    continue;
                }
                // doorway
                if z == D - 1 && (x == 2) && y <= 2 && y > 0 {
                    continue;
                }
                // windows
                let window = y == 2 && ((z == 0 && x == 2) || (x == 0 && z == 2) || (x == W - 1 && z == 2));
                if window {
                    blocks.push((x, y, z, "glass"));
                    continue;
                }
                blocks.push((x, y, z, "oak_planks"));
            }
        }
    }
    blocks
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let address = args.next().unwrap_or_else(|| "127.0.0.1:25565".into());
    let username = args.next().unwrap_or_else(|| "Menace".into());

    let bot = Bot::connect(BotConfig {
        address,
        username,
        ..Default::default()
    })?;

    // wait for the ground to exist so we can find a build site
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        let state = bot.state();
        if state.has_position {
            let (bx, _, bz) = state.position.block();
            if bot.world().chunks.contains_key(&(bx >> 4, bz >> 4)) {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    // materials in the hotbar (creative only)
    for (slot, item) in [(0i8, "oak_planks"), (1, "stone"), (2, "glass")] {
        bot.creative_slot(slot, item, 64);
    }
    std::thread::sleep(Duration::from_millis(400));

    let state = bot.state();
    let (px, _, pz) = state.position.block();
    let ground = bot
        .world()
        .highest_block(px + 4, pz + 4)
        .unwrap_or(state.position.y as i32);

    // corner of the hut, four blocks away so every block is within reach
    let origin = (px + 2, ground + 1, pz + 2);
    println!(
        "building at ({}, {}, {}) — {} blocks",
        origin.0,
        origin.1,
        origin.2,
        blueprint().len()
    );

    let mut item_for: std::collections::HashMap<&str, i8> = std::collections::HashMap::new();
    item_for.insert("oak_planks", 0);
    item_for.insert("stone", 1);
    item_for.insert("glass", 2);

    let mut placed = 0;
    let mut current_slot = -1i8;
    for (x, y, z, item) in blueprint() {
        let slot = *item_for.get(item).unwrap_or(&0);
        if slot != current_slot {
            bot.set_held_slot(slot);
            current_slot = slot;
            std::thread::sleep(Duration::from_millis(120));
        }
        let (wx, wy, wz) = (origin.0 + x, origin.1 + y, origin.2 + z);
        // place against the block below (or the one behind) so the face is valid
        bot.place_block(wx, wy - 1, wz, Face::Top);
        placed += 1;
        if placed % 25 == 0 {
            println!("  {placed} placed");
        }
        std::thread::sleep(Duration::from_millis(70));
    }

    println!("finished: {placed} blocks");
    bot.say("my house is done");
    std::thread::sleep(Duration::from_millis(300));
    bot.disconnect();
    Ok(())
}
