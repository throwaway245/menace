//! Debug helper: dump what the client believes about the spawn column.
use std::time::{Duration, Instant};
use menace_bot::{Bot, BotConfig};
use menace_world::BlockTable;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bot = Bot::connect(BotConfig {
        address: "127.0.0.1:25565".into(),
        username: "Inspector".into(),
        ..Default::default()
    })?;
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(8) {
        let st = bot.state();
        if st.has_position {
            let (bx, _, bz) = st.position.block();
            if bot.world().chunks.contains_key(&(bx >> 4, bz >> 4)) { break; }
        }
        bot.poll_event();
        std::thread::sleep(Duration::from_millis(50));
    }
    let st = bot.state();
    println!("gamemode={} pos={:?} min_y={} height={} chunks={}",
        st.gamemode, st.position, bot.world().min_y, bot.world().height, bot.world().chunk_count());
    let (bx, by, bz) = st.position.block();
    let world = bot.world();
    println!("chunk keys: {:?}", world.chunks.keys().take(10).collect::<Vec<_>>());
    if let Some(chunk) = world.chunks.get(&(bx >> 4, bz >> 4)) {
        println!("chunk {} {} sections={}", chunk.x, chunk.z, chunk.sections.len());
        for (i, s) in chunk.sections.iter().enumerate() {
            if s.non_air > 0 {
                println!("  section {i} (y {}..{}) non_air={} palette_len={}",
                    world.min_y + (i as i32) * 16, world.min_y + (i as i32) * 16 + 15, s.non_air, s.palette().len());
            }
        }
    } else {
        println!("spawn chunk not present");
    }
    for y in (by - 6)..(by + 3) {
        let s = world.get_block(bx, y, bz);
        println!("  y={y}: {} ({s})", BlockTable::get().name(s));
    }
    Ok(())
}
