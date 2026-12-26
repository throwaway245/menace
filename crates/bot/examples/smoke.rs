//! End-to-end smoke test against a real server.
//!
//! ```text
//! cargo run -p menace-bot --example smoke -- 127.0.0.1:25565
//! ```
//!
//! Logs in, waits for the spawn chunks, walks, digs, places and chats — the same
//! things the browser client does, just with no pixels.  Safe to re-run: it
//! picks a fresh column each time instead of assuming pristine terrain.

use std::time::{Duration, Instant};

use menace_bot::{Bot, BotConfig, Event, Face, Input};
use menace_world::BlockTable;

fn wait_for<F: Fn() -> bool>(bot: &Bot, timeout: Duration, what: &str, cond: F) {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if cond() {
            return;
        }
        if let Some(Event::Disconnected { reason }) = bot.poll_event() {
            panic!("kicked while waiting for {what}: {reason}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:25565".into());
    let username = std::env::args().nth(2).unwrap_or_else(|| "Menace".into());

    println!("connecting to {address} as {username}");
    let bot = Bot::connect(BotConfig {
        address: address.clone(),
        username: username.clone(),
        ..Default::default()
    })?;

    // --- wait until we know where we are and the chunk we stand in exists
    wait_for(&bot, Duration::from_secs(20), "spawn chunk", || {
        let st = bot.state();
        if !st.has_position {
            return false;
        }
        let (bx, _, bz) = st.position.block();
        bot.world().chunks.contains_key(&(bx >> 4, bz >> 4))
    });

    let state = bot.state();
    println!(
        "joined: entity_id={} gamemode={} dimension={} pos=({:.2}, {:.2}, {:.2}) chunks={}",
        state.entity_id,
        state.gamemode,
        state.dimension,
        state.position.x,
        state.position.y,
        state.position.z,
        bot.world().chunk_count()
    );

    let (px, _, pz) = state.position.block();
    let ground = bot
        .world()
        .highest_block(px, pz)
        .expect("spawn chunk is loaded");
    println!(
        "column at ({px}, {pz}): ground y={ground} ({})",
        BlockTable::get().name(bot.world().get_block(px, ground, pz))
    );
    let feet = bot.state().position.block().1;
    assert!(
        ground <= feet,
        "the player ({feet}) should not be under the ground ({ground})"
    );

    // --- walk: pick a direction that is actually free before blaming physics
    let yaw = {
        let world = bot.world();
        let (px, py, pz) = bot.state().position.block();
        [0.0f32, 90.0, 180.0, 270.0]
            .into_iter()
            .find(|yaw| {
                let dir = menace_bot::look_vector(*yaw, 0.0);
                (1..=2).all(|step| {
                    let x = px + (dir.0 * step as f64).round() as i32;
                    let z = pz + (dir.2 * step as f64).round() as i32;
                    !world.is_solid(x, py, z) && !world.is_solid(x, py + 1, z)
                })
            })
            .expect("no free direction to walk in")
    };
    let before = bot.state().position;
    bot.set_input(Input {
        forward: 1.0,
        yaw: Some(yaw),
        ..Default::default()
    });
    std::thread::sleep(Duration::from_millis(1500));
    bot.clear_input();
    let after = bot.state().position;
    println!(
        "walked (yaw {yaw}) from ({:.2}, {:.2}) to ({:.2}, {:.2})",
        before.x, before.z, after.x, after.z
    );
    assert!(
        before.horizontal_distance_to(after) > 0.5,
        "the player did not move"
    );

    // --- dig: pick a nearby column that is still solid and within reach
    // (vanilla only accepts interactions within ~4.5 blocks)
    let (px, _, pz) = bot.state().position.block();
    let (tx, tz) = (px + 2, pz);
    let ty = bot
        .world()
        .highest_block(tx, tz)
        .expect("target chunk is loaded");
    let had = bot.world().get_block(tx, ty, tz);
    let eye = bot.state().eye();
    let reach = (eye.x - tx as f64).abs().max((eye.z - tz as f64).abs());
    println!(
        "digging {} at ({tx}, {ty}, {tz}) — {reach:.1} blocks away",
        BlockTable::get().name(had)
    );
    assert!(reach < 4.5, "target is out of reach ({reach:.1} blocks)");
    bot.break_block(tx, ty, tz);
    wait_for(&bot, Duration::from_secs(5), "block break", || {
        bot.world().get_block(tx, ty, tz) != had
    });
    println!(
        "block is now {}",
        BlockTable::get().name(bot.world().get_block(tx, ty, tz))
    );

    // --- place a block on top of the one we just cleared
    let air = BlockTable::get().air();
    assert_eq!(bot.world().get_block(tx, ty, tz), air, "the dig should leave air");
    bot.creative_slot(0, "stone", 64);
    std::thread::sleep(Duration::from_millis(250));
    bot.set_held_slot(0);
    std::thread::sleep(Duration::from_millis(250));
    println!("placing stone at ({tx}, {}, {tz})", ty + 1);
    // place against the top face of a solid neighbour (the floor at ty-1)
    bot.place_block(tx, ty - 1, tz, Face::Top);
    wait_for(&bot, Duration::from_secs(5), "block place", || {
        bot.world().get_block(tx, ty, tz) != air
    });
    println!(
        "placed block is {}",
        BlockTable::get().name(bot.world().get_block(tx, ty, tz))
    );
    // clean up so repeated runs keep finding bare ground
    std::thread::sleep(Duration::from_millis(200));
    bot.break_block(tx, ty, tz);

    // --- chat
    bot.say("hello from menace");
    let mut heard = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match bot.next_event_timeout(Duration::from_millis(200)) {
            Some(Event::Chat(entry)) => {
                println!("chat: {}", entry.plain);
                if entry.plain.contains("hello from menace") {
                    heard = true;
                }
            }
            Some(Event::Disconnected { reason }) => panic!("kicked: {reason}"),
            _ => {}
        }
        if heard {
            break;
        }
    }
    assert!(heard, "our own chat message never came back");

    // --- the shared state the browser reads
    let snapshot = bot.snapshot();
    println!(
        "snapshot: {} entities, {} players, health {}, gamemode {}",
        snapshot.entities.len(),
        snapshot.players.len(),
        snapshot.player.health,
        snapshot.player.gamemode
    );

    bot.disconnect();
    println!("smoke test passed");
    Ok(())
}
