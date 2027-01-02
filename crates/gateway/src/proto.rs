//! The wire format between the Rust gateway and the browser client.
//!
//! Binary for bulk data (block table, chunks, block edits) and JSON for
//! low-volume state (player, entities, chat).  Everything is little endian,
//! matching what `DataView` does natively in JavaScript.
//!
//! ```text
//!   server -> browser
//!     0x10  block table   [names][states][colours]  (sent once per connection)
//!     0x01  chunk         cx, cz, sections…
//!     0x02  block edits   (x, y, z, state)*
//!     0x03  unload chunk  cx, cz
//!   browser -> server
//!     text frames, one JSON object per message
//! ```

use menace_bot::{Entity, PlayerInfo, PlayerState, Vec3};
use menace_json::Json;
use menace_world::{BlockTable, World};

pub const MSG_BLOCK_TABLE: u8 = 0x10;
pub const MSG_CHUNK: u8 = 0x01;
pub const MSG_BLOCKS: u8 = 0x02;
pub const MSG_UNLOAD: u8 = 0x03;

/// Encode the block registry once: names, per-state shape/flags, colours.
pub fn encode_block_table() -> Vec<u8> {
    let table = BlockTable::get();
    let names = table.all_names();
    let mut out = Vec::with_capacity(24 + names.len() * 20 + table.len() * 4);

    out.push(MSG_BLOCK_TABLE);
    out.extend_from_slice(&(names.len() as u16).to_le_bytes());
    for name in names {
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
    }

    // per state: name id (u16), shape (u8), flags (u8), packed props (u16)
    // props bits: 0-2 facing, 3 top half, 4-5 axis, 6-9 level
    out.extend_from_slice(&(table.len() as u32).to_le_bytes());
    for id in 0..table.len() as u16 {
        let state = table.state(id);
        out.extend_from_slice(&state.name_id.to_le_bytes());
        out.push(state.shape as u8);
        out.push(state.flags);
        out.extend_from_slice(&state.props.to_le_bytes());
    }

    // per name: rgb + tint flag
    for id in 0..names.len() {
        let color = table.color_of_name(&names[id]).unwrap_or([128, 128, 128, 0]);
        out.extend_from_slice(&color);
    }
    out
}

/// Encode one chunk: x, z, then each non-empty section with a packed palette.
pub fn encode_chunk(world: &World, x: i32, z: i32) -> Option<Vec<u8>> {
    let chunk = world.chunks.get(&(x, z))?;
    let mut out = Vec::with_capacity(4096);
    out.push(MSG_CHUNK);
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&z.to_le_bytes());

    let non_empty: Vec<(usize, &menace_world::Section)> = chunk
        .sections
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.is_empty())
        .collect();
    out.push(non_empty.len().min(255) as u8);

    for (index, section) in non_empty.iter().take(255) {
        let y = ((world.min_y / 16) + *index as i32) as i8;
        out.push(y as u8);

        let palette = section.palette();
        out.extend_from_slice(&(palette.len() as u16).to_le_bytes());
        for entry in palette {
            out.extend_from_slice(&entry.to_le_bytes());
        }

        // The section already keeps its palette indices packed — re-pack them
        // straight into u32 words instead of decoding every cell and looking
        // it up in a state->index hash map.
        let (bits, words_buf) = section.pack_words_u32();
        out.push(bits);
        if bits == 0 {
            continue;
        }
        out.extend_from_slice(&(words_buf.len() as u16).to_le_bytes());
        for word in words_buf {
            out.extend_from_slice(&word.to_le_bytes());
        }
    }
    Some(out)
}

pub fn encode_blocks(changes: &[menace_bot::BlockChange]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + changes.len() * 11);
    out.push(MSG_BLOCKS);
    out.extend_from_slice(&(changes.len() as u32).to_le_bytes());
    for change in changes {
        out.extend_from_slice(&change.x.to_le_bytes());
        out.extend_from_slice(&(change.y as i16).to_le_bytes());
        out.extend_from_slice(&change.z.to_le_bytes());
        out.extend_from_slice(&change.state.to_le_bytes());
    }
    out
}

pub fn encode_unload(x: i32, z: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(9);
    out.push(MSG_UNLOAD);
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&z.to_le_bytes());
    out
}

fn vec3_json(v: Vec3) -> Json {
    Json::Array(vec![
        Json::Float(round(v.x, 3)),
        Json::Float(round(v.y, 3)),
        Json::Float(round(v.z, 3)),
    ])
}

fn round(v: f64, places: u32) -> f64 {
    let m = 10f64.powi(places as i32);
    (v * m).round() / m
}

/// Player + entities + world metadata, as JSON.
pub fn encode_state(
    player: &PlayerState,
    entities: &[Entity],
    players: &[PlayerInfo],
    entity_limit: usize,
    tick: u64,
    latency: i32,
    connected: bool,
) -> String {
    let mut root = Json::obj()
        .with("t", "state")
        .with("tick", tick as i64)
        .with("connected", connected)
        .with("ping", latency as i64);
    let mut player_obj = Json::obj()
        .with("pos", vec3_json(player.position))
        .with("eye", vec3_json(player.eye()))
        .with("task", player.task.clone())
        .with("task_detail", player.task_detail.clone())
        .with("notice", player.notice.clone())
        .with("notice_seq", player.notice_seq as i64)
        .with("yaw", player.yaw as f64)
        .with("pitch", player.pitch as f64)
        .with("on_ground", player.on_ground)
        .with("health", player.health as f64)
        .with("food", player.food as i64)
        .with("gamemode", player.gamemode as i64)
        .with("flying", player.flying)
        .with("sneaking", player.sneaking)
        .with("sprinting", player.sprinting)
        .with("entity_id", player.entity_id as i64)
        .with("held_slot", player.held_slot as i64)
        .with("view_distance", player.view_distance as i64)
        .with("dimension", player.dimension.clone())
        .with("time", player.world_time)
        .with("world_age", player.world_age)
        .with(
            "digging",
            match player.digging {
                Some((x, y, z, progress)) => Json::Array(vec![
                    Json::Int(x as i64),
                    Json::Int(y as i64),
                    Json::Int(z as i64),
                    Json::Float(round(progress as f64, 3)),
                ]),
                // Absent rather than null so the page can just check the key.
                None => Json::Null,
            },
        )
        .with(
            "breaking_block",
            match player.breaking_block {
                Some((x, y, z, stage)) => Json::Array(vec![
                    Json::Int(x as i64),
                    Json::Int(y as i64),
                    Json::Int(z as i64),
                    Json::Int(stage as i64),
                ]),
                None => Json::Null,
            },
        )
        .with(
            "hotbar",
            Json::Array(
                player
                    .hotbar
                    .iter()
                    .map(|s| {
                        Json::obj()
                            .with("id", s.item_id as i64)
                            .with("count", s.count as i64)
                    })
                    .collect(),
            ),
        )
        .with(
            // The full window-0 inventory (46 slots in server numbering),
            // for the browser's inventory screen (E key).
            "inventory",
            Json::Array(
                player
                    .inventory
                    .iter()
                    .map(|s| {
                        Json::obj()
                            .with("id", s.item_id as i64)
                            .with("count", s.count as i64)
                    })
                    .collect(),
            ),
        )
        .with(
            // What is on the mouse cursor while a screen is open.
            "cursor",
            Json::obj()
                .with("id", player.cursor_stack.item_id as i64)
                .with("count", player.cursor_stack.count as i64),
        );

    // The container the player currently has open, if any. The page does not
    // have to use it; library consumers can read the same data from the bot.
    if let Some(container) = &player.container {
        player_obj = player_obj.with(
            "container",
            Json::obj()
                .with("window_id", container.window_id as i64)
                .with("menu", container.menu_type as i64)
                .with("title", container.title.clone())
                .with(
                    "slots",
                    Json::Array(
                        container
                            .slots
                            .iter()
                            .map(|stack| {
                                Json::obj()
                                    .with("id", stack.item_id as i64)
                                    .with("count", stack.count as i64)
                            })
                            .collect(),
                    ),
                ),
        );
    }
    root = root.with("player", player_obj);

    let mut list = Vec::new();
    for entity in entities.iter().take(entity_limit) {
        let mut obj = Json::obj()
            .with("id", entity.id as i64)
            .with("kind", entity.kind_name.clone())
            .with("pos", vec3_json(entity.position))
            .with("yaw", entity.yaw as f64)
            .with("pitch", entity.pitch as f64)
            .with("player", entity.is_player);
        if entity.armor.iter().any(|&id| id != 0) {
            obj = obj.with(
                "armor_ids",
                Json::Array(entity.armor.iter().map(|&id| Json::Int(id as i64)).collect()),
            );
        }
        list.push(obj);
    }
    root = root.with("entities", Json::Array(list));

    // The tab list, so the page can say who else is here. Unlisted players are
    // included: "listed" only controls the tab list on the server's side.
    let mut tab = Vec::new();
    for info in players.iter().take(entity_limit) {
        tab.push(
            Json::obj()
                .with("name", info.name.clone())
                .with("gamemode", info.gamemode as i64)
                .with("latency", info.latency as i64)
                .with(
                    "display",
                    info.display_name.clone().unwrap_or_else(|| info.name.clone()),
                ),
        );
    }
    root = root.with("players", Json::Array(tab));
    root.to_string()
}

pub fn encode_hello(
    username: &str,
    server: &str,
    dimension: &str,
    min_y: i32,
    height: i32,
    version: &str,
) -> String {
    Json::obj()
        .with("t", "hello")
        .with("username", username.to_string())
        .with("server", server.to_string())
        .with("dimension", dimension.to_string())
        .with("min_y", min_y as i64)
        .with("height", height as i64)
        .with("version", version.to_string())
        .to_string()
}

pub fn encode_chat(
    seq: u64,
    plain: &str,
    raw: &str,
    sender: Option<&str>,
    overlay: bool,
) -> String {
    let mut msg = Json::obj()
        .with("t", "chat")
        .with("seq", seq as i64)
        .with("text", plain.to_string())
        .with("overlay", overlay);
    if let Some(name) = sender {
        msg = msg.with("sender", name.to_string());
    }
    if let Ok(json) = Json::parse(raw) {
        msg = msg.with("component", json);
    }
    msg.to_string()
}

pub fn encode_event(kind: &str, detail: &str) -> String {
    Json::obj()
        .with("t", "event")
        .with("kind", kind.to_string())
        .with("detail", detail.to_string())
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use menace_bot::{Container, ItemStack};

    #[test]
    fn block_table_roundtrip_sizes() {
        let bytes = encode_block_table();
        assert_eq!(bytes[0], MSG_BLOCK_TABLE);
        let names = u16::from_le_bytes([bytes[1], bytes[2]]) as usize;
        assert!(names > 900, "got {names} names");
        assert!(bytes.len() > 100_000, "table payload looks too small");
    }

    #[test]
    fn chunk_encoding_has_the_expected_shape() {
        let mut world = World::new(-64, 384);
        world.ensure_chunk(0, 0);
        let stone = BlockTable::get().state_id("stone").unwrap();
        for x in 0..16 {
            for z in 0..16 {
                world.set_block(x, 0, z, stone);
            }
        }
        let bytes = encode_chunk(&world, 0, 0).expect("chunk exists");
        assert_eq!(bytes[0], MSG_CHUNK);
        assert_eq!(&bytes[1..5], &0i32.to_le_bytes());
        let sections = bytes[9];
        assert_eq!(sections, 1, "only one section has blocks");
        // section y is absolute (min_y/16 + index), i.e. 0 for the block at y=0
        assert_eq!(bytes[10] as i8, 0);
        assert!(encode_chunk(&world, 9, 9).is_none());
    }

    #[test]
    fn state_json_is_valid_json() {
        let player = PlayerState::default();
        let players = vec![PlayerInfo {
            name: "Menace".into(),
            gamemode: 1,
            latency: 3,
            ..Default::default()
        }];
        let json = encode_state(&player, &[], &players, 32, 7, 12, true);
        let parsed = Json::parse(&json).expect("valid json");
        assert_eq!(parsed.get("t").and_then(|v| v.as_str()), Some("state"));
        assert_eq!(parsed.path("player.health").and_then(|v| v.as_f64()), Some(20.0));
        // the tab list reaches the page, display name falling back to the name
        assert_eq!(
            parsed.path("players.0.name").and_then(|v| v.as_str()),
            Some("Menace")
        );
        assert_eq!(
            parsed.path("players.0.display").and_then(|v| v.as_str()),
            Some("Menace")
        );
        assert_eq!(
            parsed.path("player.view_distance").and_then(|v| v.as_i64()),
            Some(8)
        );
    }

    #[test]
    fn chat_json_includes_optional_sender() {
        let with_sender = encode_chat(3, "hello", r#"{"text":"hello"}"#, Some("Steve"), false);
        let parsed = Json::parse(&with_sender).expect("valid json");
        assert_eq!(parsed.get("sender").and_then(|v| v.as_str()), Some("Steve"));
        assert_eq!(parsed.get("text").and_then(|v| v.as_str()), Some("hello"));

        let without_sender = encode_chat(4, "hi", r#"{"text":"hi"}"#, None, true);
        let parsed2 = Json::parse(&without_sender).expect("valid json");
        assert!(parsed2.get("sender").is_none());
        assert_eq!(parsed2.get("overlay").and_then(|v| v.as_bool()), Some(true));
    }

    #[test]
    fn state_json_emits_armor_ids_only_when_equipped() {
        let player = PlayerState::default();
        let bare = Entity::new(6);
        let mut geared = Entity::new(7);
        geared.armor = [0, 0, 0, 782];
        let json = encode_state(&player, &[bare, geared], &[], 32, 1, 0, true);
        let parsed = Json::parse(&json).expect("valid json");
        assert!(parsed.path("entities.0.armor_ids").is_none());
        assert_eq!(
            parsed.path("entities.1.armor_ids.3").and_then(|v| v.as_i64()),
            Some(782)
        );
    }

    #[test]
    fn state_json_includes_the_open_container() {
        let mut player = PlayerState::default();
        player.container = Some(Container {
            window_id: 2,
            menu_type: 0,
            title: "chest".into(),
            state_id: 7,
            slots: vec![ItemStack { item_id: 5, count: 3 }, ItemStack::default()],
        });
        let json = encode_state(&player, &[], &[], 32, 1, 0, true);
        let parsed = Json::parse(&json).expect("valid json");
        assert_eq!(
            parsed.path("player.container.title").and_then(|v| v.as_str()),
            Some("chest")
        );
        assert_eq!(
            parsed.path("player.container.slots.0.id").and_then(|v| v.as_i64()),
            Some(5)
        );
        assert_eq!(
            parsed.path("player.container.slots.0.count").and_then(|v| v.as_i64()),
            Some(3)
        );
        // closed container: the key is absent
        let closed = encode_state(&PlayerState::default(), &[], &[], 32, 1, 0, true);
        let parsed = Json::parse(&closed).expect("valid json");
        assert!(parsed.path("player.container").is_none());
    }

    #[test]
    fn state_json_includes_inventory_and_cursor() {
        let mut player = PlayerState::default();
        player.inventory[36] = ItemStack { item_id: 99, count: 12 };
        player.inventory[45] = ItemStack { item_id: 7, count: 1 };
        player.cursor_stack = ItemStack { item_id: 5, count: 3 };
        let json = encode_state(&player, &[], &[], 32, 1, 0, true);
        let parsed = Json::parse(&json).expect("valid json");
        assert_eq!(parsed.path("player.inventory.36.id").and_then(|v| v.as_i64()), Some(99));
        assert_eq!(parsed.path("player.inventory.36.count").and_then(|v| v.as_i64()), Some(12));
        assert_eq!(parsed.path("player.inventory.45.id").and_then(|v| v.as_i64()), Some(7));
        assert_eq!(parsed.path("player.cursor.id").and_then(|v| v.as_i64()), Some(5));
        assert_eq!(parsed.path("player.cursor.count").and_then(|v| v.as_i64()), Some(3));
    }
}
