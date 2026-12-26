//! Debug helper: hold "forward" and print the tick-by-tick position + state.
use std::time::{Duration, Instant};

use menace_bot::{Bot, BotConfig, Input};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bot = Bot::connect(BotConfig {
        address: "127.0.0.1:25565".into(),
        username: std::env::args().nth(1).unwrap_or_else(|| "Walker".into()),
        ..Default::default()
    })?;

    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10) {
        let st = bot.state();
        if st.has_position {
            let (bx, _, bz) = st.position.block();
            if bot.world().chunks.contains_key(&(bx >> 4, bz >> 4)) {
                break;
            }
        }
        while let Some(ev) = bot.poll_event() {
            if !matches!(ev, menace_bot::Event::ChunkLoaded { .. }) {
                println!("  early event: {ev:?}");
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    {
        let world = bot.world();
        let st = bot.state();
        let (bx, _, bz) = st.position.block();
        let (cx, cz) = (bx >> 4, bz >> 4);
        println!(
            "world min_y={} height={} sections={} chunks={}",
            world.min_y,
            world.height,
            world.section_count(),
            world.chunk_count()
        );
        let mut missing = Vec::new();
        for dz in -3i32..=3 {
            for dx in -3i32..=3 {
                if !world.chunks.contains_key(&(cx + dx, cz + dz)) {
                    missing.push((cx + dx, cz + dz));
                }
            }
        }
        println!("centre chunk ({cx},{cz}) missing around: {missing:?}");
    }

    let mode = std::env::args().nth(2).unwrap_or_else(|| "input".into());
    if mode == "goto" {
        let state = bot.state();
        let (x, z) = (state.position.x, state.position.z);
        println!("goto ({x}, {}) from ({}, {})", z + 10.0, x, z);
        bot.goto(x, z + 10.0);
    } else {
        bot.set_input(Input {
            forward: 1.0,
            yaw: Some(0.0),
            ..Default::default()
        });
    }

    let started = Instant::now();
    let mut last_tick = 0;
    while started.elapsed() < Duration::from_millis(2500) {
        let st = bot.state();
        let tick = bot.tick();
        if tick != last_tick {
            last_tick = tick;
            let (bx, by, bz) = st.position.block();
            let world = bot.world();
            println!(
                "tick {tick:>4} pos=({:7.3},{:7.3},{:7.3}) on_ground={} vel=({:.3},{:.3},{:.3}) chunks={} here={} block_here={}",
                st.position.x, st.position.y, st.position.z, st.on_ground,
                st.velocity.x, st.velocity.y, st.velocity.z,
                world.chunk_count(),
                world.chunks.contains_key(&(bx >> 4, bz >> 4)),
                world.get_block(bx, by - 1, bz),
            );
        }
        while let Some(ev) = bot.poll_event() {
            println!("  event: {ev:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}
