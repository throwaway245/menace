//! `watch` — react to server events from plain Rust.
//!
//! ```text
//! cargo run -p menace-bot --example watch -- 127.0.0.1:25565 Menace
//! ```
//!
//! Prints chat, joins/leaves, health changes and block edits, greets players,
//! and walks over to anyone who says "come".  The interesting part is how
//! little there is to it: the bot runs its own packet loop on a background
//! thread and hands you events.

use std::time::{Duration, Instant};

use menace_bot::{Bot, BotConfig, Event, Snapshot, Uuid};

/// Our own UUID, so we never try to walk to ourselves.
fn player_uuid(snapshot: &Snapshot, username: &str) -> Option<Uuid> {
    snapshot
        .players
        .iter()
        .find(|(_, info)| info.name.eq_ignore_ascii_case(username))
        .map(|(uuid, _)| *uuid)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let address = args.next().unwrap_or_else(|| "127.0.0.1:25565".into());
    let username = args.next().unwrap_or_else(|| "Menace".into());

    let bot = Bot::connect(BotConfig {
        address,
        username: username.clone(),
        ..Default::default()
    })?;

    let state = bot.state();
    println!(
        "watching as {} in {} ({} chunks loaded)",
        state.username,
        state.dimension,
        bot.world().chunk_count()
    );
    println!("say 'come' in chat and I will walk to you; ctrl-c to stop");

    let mut last_report = Instant::now();
    loop {
        match bot.next_event_timeout(Duration::from_millis(250)) {
            Some(Event::Chat(entry)) => {
                println!("[chat] {}", entry.plain);
                let text = entry.plain.to_lowercase();
                if text.contains(&username.to_lowercase()) && text.contains("come") {
                    // walk to the nearest player entity
                    let snapshot = bot.snapshot();
                    let me = bot.state().position;
                    let nearest = snapshot
                        .entities
                        .values()
                        .filter(|entity| entity.is_player && entity.uuid != player_uuid(&snapshot, &username))
                        .min_by(|a, b| {
                            let da = a.position.distance_to(me);
                            let db = b.position.distance_to(me);
                            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                        })
                        .cloned();
                    match nearest {
                        Some(entity) => {
                            let name = entity
                                .uuid
                                .and_then(|uuid| snapshot.players.get(&uuid))
                                .map(|info| info.name.clone())
                                .unwrap_or_else(|| "someone".into());
                            println!("  walking to {name} at {:?}", entity.position);
                            bot.goto(entity.position.x, entity.position.z);
                        }
                        None => bot.say("I don't see anyone nearby"),
                    }
                }
            }
            Some(Event::PlayerJoined(player)) => {
                println!("+ {} joined", player.name);
                bot.say(format!("hi {}", player.name));
            }
            Some(Event::PlayerLeft(uuid)) => println!("- {uuid:032x} left"),
            Some(Event::HealthChanged { health, food }) => {
                println!("health {health} food {food}");
            }
            Some(Event::Died { message }) => {
                println!("died: {}", message.unwrap_or_default());
            }
            Some(Event::BlockChanged(change)) => {
                let name = menace_bot::world::BlockTable::get().name(change.state);
                println!(
                    "block at ({}, {}, {}) -> {}",
                    change.x, change.y, change.z, name
                );
            }
            Some(Event::Disconnected { reason }) => {
                println!("disconnected: {reason}");
                return Ok(());
            }
            Some(Event::Closed) => {
                println!("connection closed");
                return Ok(());
            }
            Some(_) => {}
            None => {
                // nothing to do: report where we are now and then
                if last_report.elapsed() > Duration::from_secs(30) {
                    last_report = Instant::now();
                    let state = bot.state();
                    println!(
                        "… at ({:.1}, {:.1}, {:.1}) ping {}ms, {} entities",
                        state.position.x,
                        state.position.y,
                        state.position.z,
                        bot.latency_ms(),
                        bot.snapshot().entities.len()
                    );
                }
            }
        }
    }
}
