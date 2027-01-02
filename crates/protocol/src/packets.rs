//! Clientbound packet decoding.
//!
//! Design notes:
//!
//! * We decode the packets a *client* actually needs in order to play and to be
//!   useful programmatically.  Anything else is surfaced as `Packet::Unknown`
//!   with the raw payload, so nothing is ever silently dropped and adding
//!   support later is mechanical.
//! * Every parser is defensive: a malformed packet must not take down the
//!   connection, so `packet()` returns a `Result` and the caller logs it.
//! * Chat components in 1.20.1 are JSON strings, which we keep verbatim
//!   (`raw_json`) plus a flattened plain-text form for automation.

use std::collections::BTreeMap;

use menace_json::Json;
use menace_nbt::Tag;

use crate::buf::{err, ProtoError, Reader, Result};
use crate::chunk::{decode_chunk_packet, decode_section_blocks, ChunkData};
use crate::ids::clientbound;

#[derive(Clone, Debug)]
pub struct JoinGame {
    pub entity_id: i32,
    pub hardcore: bool,
    pub gamemode: u8,
    pub previous_gamemode: i8,
    pub dimension_names: Vec<String>,
    pub registry_codec: Tag,
    pub dimension_type: String,
    pub dimension_name: String,
    pub hashed_seed: i64,
    pub max_players: i32,
    pub view_distance: i32,
    pub simulation_distance: i32,
    pub reduced_debug: bool,
    pub enable_respawn_screen: bool,
    pub is_debug: bool,
    pub is_flat: bool,
    pub death_location: Option<(String, (i32, i32, i32))>,
    pub portal_cooldown: i32,
}

/// Everything the world needs to know about a dimension, lifted out of the
/// registry codec that arrives with `Join Game`.
#[derive(Clone, Debug, PartialEq)]
pub struct DimensionInfo {
    pub name: String,
    pub min_y: i32,
    pub height: i32,
    pub logical_height: i32,
    pub has_skylight: bool,
    pub has_ceiling: bool,
    pub ultrawarm: bool,
    pub coordinate_scale: f64,
    pub ambient_light: f32,
    pub fixed_time: Option<i64>,
}

impl DimensionInfo {
    pub fn section_count(&self) -> usize {
        (self.height / 16).max(0) as usize
    }

    fn from_nbt(name: &str, element: &Tag) -> DimensionInfo {
        DimensionInfo {
            name: name.to_string(),
            min_y: element.path("min_y").and_then(|t| t.as_i64()).unwrap_or(-64) as i32,
            height: element.path("height").and_then(|t| t.as_i64()).unwrap_or(384) as i32,
            logical_height: element
                .path("logical_height")
                .and_then(|t| t.as_i64())
                .unwrap_or(384) as i32,
            has_skylight: element
                .path("has_skylight")
                .and_then(|t| t.as_bool())
                .unwrap_or(true),
            has_ceiling: element
                .path("has_ceiling")
                .and_then(|t| t.as_bool())
                .unwrap_or(false),
            ultrawarm: element.path("ultrawarm").and_then(|t| t.as_bool()).unwrap_or(false),
            coordinate_scale: element
                .path("coordinate_scale")
                .and_then(|t| t.as_f64())
                .unwrap_or(1.0),
            ambient_light: element
                .path("ambient_light")
                .and_then(|t| t.as_f64())
                .unwrap_or(0.0) as f32,
            fixed_time: element.path("fixed_time").and_then(|t| t.as_i64()),
        }
    }
}

impl JoinGame {
    pub fn dimension(&self) -> DimensionInfo {
        // The registry codec holds the dimension types keyed by name.
        if let Some(list) = self
            .registry_codec
            .path("minecraft:dimension_type/value")
            .and_then(|t| t.as_list())
        {
            for entry in list {
                let name = entry.path("name").and_then(|t| t.as_str()).unwrap_or("");
                if name == self.dimension_type {
                    if let Some(element) = entry.get("element") {
                        return DimensionInfo::from_nbt(name, element);
                    }
                }
            }
        }
        // Diagnostics: say which dimension types the registry actually held,
        // so a server with a custom dimension is easy to spot in the logs.
        let known: Vec<String> = self
            .registry_codec
            .path("minecraft:dimension_type/value")
            .and_then(|t| t.as_list())
            .map(|list| {
                list.iter()
                    .filter_map(|e| e.path("name").and_then(|t| t.as_str()).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        // Fallback when the registry does not list the dimension type (seen
        // behind proxies that send an empty codec).  Use vanilla's bounds for
        // the standard dimension types: the End and the Nether are 0..256,
        // the Overworld is -64..320.  Using -64..320 for the End put the
        // bot's chunk lookups 64 blocks off and misparsed every chunk
        // (16 sections in the packet, 24 assumed).
        let bare = self.dimension_type.trim_start_matches("minecraft:");
        let (min_y, height) = match bare {
            "the_end" | "end" | "the_nether" | "nether" => (0, 256),
            _ => (-64, 384),
        };
        eprintln!(
            "[join] dimension type {:?} not in registry {:?}; using {} bounds {}..{}",
            self.dimension_type,
            known,
            bare,
            min_y,
            min_y + height
        );
        DimensionInfo {
            name: self.dimension_type.clone(),
            min_y,
            height,
            logical_height: height,
            has_skylight: true,
            has_ceiling: false,
            ultrawarm: false,
            coordinate_scale: 1.0,
            ambient_light: 0.0,
            fixed_time: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChatMessage {
    pub raw_json: String,
    pub plain: String,
    pub overlay: bool,
    pub sender: Option<u128>,
    pub verified: bool,
}

impl ChatMessage {
    fn from_json(raw: String, overlay: bool, sender: Option<u128>) -> ChatMessage {
        let plain = Json::parse(&raw)
            .map(|j| j.to_plain_text())
            .unwrap_or_else(|_| raw.clone());
        ChatMessage {
            raw_json: raw,
            plain,
            overlay,
            sender,
            verified: sender.is_some(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PlayerInfoEntry {
    pub uuid: u128,
    pub name: Option<String>,
    pub gamemode: Option<u8>,
    pub latency: Option<i32>,
    pub display_name: Option<String>,
    pub listed: Option<bool>,
}

#[derive(Clone, Debug, Default)]
pub struct PlayerInfoUpdate {
    pub actions: u8,
    pub entries: Vec<PlayerInfoEntry>,
}

#[derive(Clone, Debug)]
pub struct SpawnEntity {
    pub entity_id: i32,
    pub uuid: u128,
    pub kind: i32,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub pitch: f32,
    pub yaw: f32,
    pub head_yaw: f32,
    pub velocity: (i16, i16, i16),
}

#[derive(Clone, Debug)]
pub struct SpawnPlayer {
    pub entity_id: i32,
    pub uuid: u128,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
}

/// One attribute entry from `Update Attributes`: the base value the
/// server assigned and every modifier (uuid, amount, operation 0/1/2).
#[derive(Clone, Debug)]
pub struct AttributeUpdate {
    pub key: String,
    pub base: f64,
    pub modifiers: Vec<(u128, f64, i32)>,
}

impl AttributeUpdate {
    /// Vanilla effective value: base + flat adds, then base × percentage
    /// adds, then each percentage-of-total multiply in order.
    pub fn effective(&self) -> f64 {
        let mut v = self.base;
        let mut pct_add = 0.0;
        for &(_, amount, op) in &self.modifiers {
            match op {
                0 => v += amount,
                1 => pct_add += amount,
                _ => {}
            }
        }
        v += self.base * pct_add;
        for &(_, amount, op) in &self.modifiers {
            if op == 2 {
                v *= 1.0 + amount;
            }
        }
        v
    }
}

#[derive(Clone, Debug)]
pub enum Packet {
    // ---- login
    DisconnectLogin { reason: ChatMessage },
    EncryptionRequest {
        server_id: String,
        public_key: Vec<u8>,
        verify_token: Vec<u8>,
    },
    LoginSuccess {
        uuid: u128,
        username: String,
        properties: Vec<(String, String, Option<String>)>,
    },
    SetCompression { threshold: i32 },
    LoginPluginRequest {
        message_id: i32,
        channel: String,
        data: Vec<u8>,
    },
    /// `Resource Pack` (play state).  The bot answers this with a decline so
    /// servers that require an answer don't stall waiting for one.
    ResourcePack {
        uuid: u128,
        url: String,
    },

    // ---- play
    Disconnect { reason: ChatMessage },
    JoinGame(Box<JoinGame>),
    ChunkData(Box<ChunkData>),
    UnloadChunk {
        x: i32,
        z: i32,
    },
    BlockUpdate {
        x: i32,
        y: i32,
        z: i32,
        state: u16,
    },
    SectionBlocks {
        section: i64,
        updates: Vec<(i32, i32, i32, u16)>,
    },
    KeepAlive(i64),
    Ping(i32),
    Chat(ChatMessage),
    PlayerInfoUpdate(PlayerInfoUpdate),
    PlayerInfoRemove(Vec<u128>),
    PlayerPosition {
        x: f64,
        y: f64,
        z: f64,
        yaw: f32,
        pitch: f32,
        flags: u8,
        teleport_id: i32,
        dismount: bool,
    },
    SetHealth {
        health: f32,
        food: i32,
        saturation: f32,
    },
    SetExperience {
        progress: f32,
        level: i32,
        total: i32,
    },
    /// `Player Abilities` (0x34): the server's view of flying/creative.
    Abilities {
        flags: u8,
        flying_speed: f32,
        fov_modifier: f32,
    },
    SetCenterChunk {
        x: i32,
        z: i32,
    },
    SetRenderDistance(i32),
    SetDefaultSpawn {
        x: i32,
        y: i32,
        z: i32,
        angle: f32,
    },
    GameEvent {
        event: u8,
        value: f32,
    },
    UpdateTime {
        world_age: i64,
        time_of_day: i64,
    },
    SpawnEntity(Box<SpawnEntity>),
    SpawnPlayer(Box<SpawnPlayer>),
    EntityPosition {
        entity_id: i32,
        dx: i16,
        dy: i16,
        dz: i16,
        yaw: Option<f32>,
        pitch: Option<f32>,
        on_ground: bool,
    },
    TeleportEntity {
        entity_id: i32,
        x: f64,
        y: f64,
        z: f64,
        yaw: f32,
        pitch: f32,
        on_ground: bool,
    },
    EntityVelocity {
        entity_id: i32,
        velocity: (i16, i16, i16),
    },
    RemoveEntities(Vec<i32>),
    /// `Set Head Rotation` (0x42): rotates an entity's head independently of
    /// its body yaw. Without this, all mobs face forward like they have no
    /// neck. The angle is in turns (0..256 → 0°..360°).
    SetHeadRotation {
        entity_id: i32,
        head_yaw: f32,
    },
    /// `Entity Event` (0x1C): server-initiated animations such as the death
    /// effect (3), the wolf-shake (6), eating-finished (9), the totem-of-
    /// undying pop (35) and the iron-golem-crack (42-46).
    EntityEvent {
        entity_id: i32,
        status: i8,
    },
    /// `Change Difficulty` (0x0C): the server's current difficulty plus a
    /// flag for whether it is locked.
    ChangeDifficulty {
        difficulty: u8,
        locked: bool,
    },
    /// `Explosion` (0x1D): server-sent explosion origin, velocity push and
    /// the list of blocks it destroyed. Without consuming the whole packet
    /// the parser would desync and mis-parse every following packet.
    Explosion {
        x: f64,
        y: f64,
        z: f64,
        velocity: (f32, f32, f32),
        records: Vec<(i8, i8, i8)>,
    },
    /// `Set Entity Metadata` (0x52): arbitrary key/value pairs the server
    /// attaches to entities (nametags, item-stack-on-ground contents,
    /// armor-stand pose…). Metadata encoding is baroque and differs per
    /// entity type; we skip the whole packet (consuming bytes correctly) so
    /// the parser stays in sync and we still get the entity's position.
    SetEntityMetadata {
        entity_id: i32,
        _bytes: Vec<u8>,
    },
    /// `Chunk Biomes` (0x0D): biome data for one or more columns, sent
    /// alongside the chunk in 1.19.4+ (and still in 1.20.1). We don't
    /// render biomes yet but must consume the packet to keep parsing in
    /// sync.
    ChunkBiomes {
        _bytes: Vec<u8>,
    },
    /// `Pickup Item` (0x67): item-collected animation — the collector
    /// entity id, the item entity id, and the stack count.
    PickupItem {
        collected_id: i32,
        collector_id: i32,
        amount: i32,
    },
    /// `Entity Animation` (0x04): plays an animation on an entity, such as
    /// arm swing (0) or critical hit (4). Used for visual feedback.
    EntityAnimation {
        entity_id: i32,
        animation: u8,
    },
    /// `Set Block Destroy Stage` (0x07): shows cracking animation on a block
    /// being broken. Stage 0-9 where 9 is about to break.
    SetBlockDestroyStage {
        entity_id: i32,
        x: i32,
        y: i32,
        z: i32,
        stage: u8,
    },
    /// `World Event` (0x25): plays a global event like block breaking sound,
    /// particle effects, or ender dragon death.
    WorldEvent {
        event_id: i32,
        x: i32,
        y: i32,
        z: i32,
        data: i32,
        disable_relative_volume: bool,
    },
    /// `Entity Sound Effect` (0x61): plays a sound at an entity's location.
    EntitySoundEffect {
        sound_id: i32,
        sound_category: i32,
        entity_id: i32,
        volume: f32,
        pitch: f32,
    },
    /// `Sound Effect` (0x62): plays a sound at a specific location.
    SoundEffect {
        sound_id: i32,
        sound_category: i32,
        x: i32,
        y: i32,
        z: i32,
        volume: f32,
        pitch: f32,
    },
    SetHeldItem(i8),
    /// Entity equipment updates: `(slot_index, item_id, count)` where slot is
    /// 0=main hand, 1=off hand, 2=boots, 3=leggings, 4=chestplate, 5=helmet.
    SetEquipment {
        entity_id: i32,
        slots: Vec<(u8, i32, i8)>,
    },
    SetContainerSlot {
        window_id: u8,
        state_id: i32,
        slot: i16,
        item_id: i32,
        count: i8,
    },
    /// Whole inventory of a window (`Set Container Content`).  Each slot is
    /// `(item id, count)`; an empty slot is `(0, 0)`.  `state_id` is the
    /// server's revision counter for that window; `Click Container` must
    /// repeat it so the server can reconcile our prediction.
    WindowItems {
        window_id: u8,
        state_id: i32,
        slots: Vec<(i32, i8)>,
        /// The stack on the cursor after this update (`(0, 0)` = empty).
        carried: (i32, i8),
    },
    OpenScreen {
        window_id: u8,
        menu_type: i32,
        title: String,
    },
    CloseContainer(u8),
    PluginMessage {
        channel: String,
        data: Vec<u8>,
    },
    Respawn {
        dimension_type: String,
        dimension_name: String,
        hashed_seed: i64,
        gamemode: u8,
        is_debug: bool,
        is_flat: bool,
    },
    FeatureFlags(Vec<String>),
    ServerData {
        motd: String,
    },
    BundleDelimiter,
    Acknowledgement(i32),
    UpdateAttributes {
        entity_id: i32,
        attributes: Vec<AttributeUpdate>,
    },
    Unknown {
        id: i32,
        data: Vec<u8>,
    },
}

impl Packet {
    pub fn name(&self) -> &'static str {
        match self {
            Packet::DisconnectLogin { .. } => "DisconnectLogin",
            Packet::EncryptionRequest { .. } => "EncryptionRequest",
            Packet::LoginSuccess { .. } => "LoginSuccess",
            Packet::SetCompression { .. } => "SetCompression",
            Packet::LoginPluginRequest { .. } => "LoginPluginRequest",
            Packet::ResourcePack { .. } => "ResourcePack",
            Packet::Disconnect { .. } => "Disconnect",
            Packet::JoinGame(_) => "JoinGame",
            Packet::ChunkData(_) => "ChunkData",
            Packet::UnloadChunk { .. } => "UnloadChunk",
            Packet::BlockUpdate { .. } => "BlockUpdate",
            Packet::SectionBlocks { .. } => "SectionBlocks",
            Packet::KeepAlive(_) => "KeepAlive",
            Packet::Ping(_) => "Ping",
            Packet::Chat(_) => "Chat",
            Packet::PlayerInfoUpdate(_) => "PlayerInfoUpdate",
            Packet::PlayerInfoRemove(_) => "PlayerInfoRemove",
            Packet::PlayerPosition { .. } => "PlayerPosition",
            Packet::SetHealth { .. } => "SetHealth",
            Packet::SetExperience { .. } => "SetExperience",
            Packet::Abilities { .. } => "Abilities",
            Packet::SetCenterChunk { .. } => "SetCenterChunk",
            Packet::SetRenderDistance(_) => "SetRenderDistance",
            Packet::SetDefaultSpawn { .. } => "SetDefaultSpawn",
            Packet::GameEvent { .. } => "GameEvent",
            Packet::UpdateTime { .. } => "UpdateTime",
            Packet::SpawnEntity(_) => "SpawnEntity",
            Packet::SpawnPlayer(_) => "SpawnPlayer",
            Packet::EntityPosition { .. } => "EntityPosition",
            Packet::TeleportEntity { .. } => "TeleportEntity",
            Packet::EntityVelocity { .. } => "EntityVelocity",
            Packet::RemoveEntities(_) => "RemoveEntities",
            Packet::SetHeadRotation { .. } => "SetHeadRotation",
            Packet::EntityEvent { .. } => "EntityEvent",
            Packet::ChangeDifficulty { .. } => "ChangeDifficulty",
            Packet::Explosion { .. } => "Explosion",
            Packet::SetEntityMetadata { .. } => "SetEntityMetadata",
            Packet::ChunkBiomes { .. } => "ChunkBiomes",
            Packet::PickupItem { .. } => "PickupItem",
            Packet::EntityAnimation { .. } => "EntityAnimation",
            Packet::SetBlockDestroyStage { .. } => "SetBlockDestroyStage",
            Packet::WorldEvent { .. } => "WorldEvent",
            Packet::EntitySoundEffect { .. } => "EntitySoundEffect",
            Packet::SoundEffect { .. } => "SoundEffect",
            Packet::SetHeldItem(_) => "SetHeldItem",
            Packet::SetEquipment { .. } => "SetEquipment",
            Packet::SetContainerSlot { .. } => "SetContainerSlot",
            Packet::WindowItems { .. } => "WindowItems",
            Packet::OpenScreen { .. } => "OpenScreen",
            Packet::CloseContainer(_) => "CloseContainer",
            Packet::PluginMessage { .. } => "PluginMessage",
            Packet::Respawn { .. } => "Respawn",
            Packet::FeatureFlags(_) => "FeatureFlags",
            Packet::ServerData { .. } => "ServerData",
            Packet::BundleDelimiter => "BundleDelimiter",
            Packet::Acknowledgement(_) => "Acknowledgement",
            Packet::UpdateAttributes { .. } => "UpdateAttributes",
            Packet::Unknown { .. } => "Unknown",
        }
    }
}

/// Decode a login-state packet.
pub fn login_packet(id: i32, data: &[u8]) -> Result<Packet> {
    let mut r = Reader::new(data);
    Ok(match id {
        clientbound::login::DISCONNECT => Packet::DisconnectLogin {
            reason: read_chat(&mut r, false, None)?,
        },
        clientbound::login::ENCRYPTION_REQUEST => {
            let server_id = r.string()?;
            let key_len = r.varint()? as usize;
            let public_key = r.take(key_len)?.to_vec();
            let token_len = r.varint()? as usize;
            let verify_token = r.take(token_len)?.to_vec();
            Packet::EncryptionRequest {
                server_id,
                public_key,
                verify_token,
            }
        }
        clientbound::login::LOGIN_SUCCESS => {
            let uuid = r.u128()?;
            let username = r.string()?;
            let n = r.varint()?;
            let mut properties = Vec::new();
            for _ in 0..n.max(0) {
                let name = r.string()?;
                let value = r.string()?;
                let signature = if r.bool()? {
                    Some(r.string()?)
                } else {
                    None
                };
                properties.push((name, value, signature));
            }
            Packet::LoginSuccess {
                uuid,
                username,
                properties,
            }
        }
        clientbound::login::SET_COMPRESSION => Packet::SetCompression {
            threshold: r.varint()?,
        },
        clientbound::login::LOGIN_PLUGIN_REQUEST => Packet::LoginPluginRequest {
            message_id: r.varint()?,
            channel: r.identifier()?,
            data: r.rest().to_vec(),
        },
        other => Packet::Unknown {
            id: other,
            data: data.to_vec(),
        },
    })
}

/// Decode a play-state packet.
pub fn play_packet(id: i32, data: &[u8], section_count: usize) -> Result<Packet> {
    let mut r = Reader::new(data);
    Ok(match id {
        clientbound::play::BUNDLE_DELIMITER => Packet::BundleDelimiter,
        clientbound::play::DISCONNECT => Packet::Disconnect {
            reason: read_chat(&mut r, false, None)?,
        },
        clientbound::play::LOGIN => {
            let entity_id = r.i32()?;
            let hardcore = r.bool()?;
            let gamemode = r.u8()?;
            let previous_gamemode = r.i8()?;
            let n = r.varint()?;
            let mut dimension_names = Vec::new();
            for _ in 0..n.max(0) {
                dimension_names.push(r.identifier()?);
            }
            let (registry_codec, used) = crate::chunk::decode_nbt_any(&r)?;
            r.take(used)?;
            let dimension_type = r.identifier()?;
            let dimension_name = r.identifier()?;
            let hashed_seed = r.i64()?;
            let max_players = r.varint()?;
            let view_distance = r.varint()?;
            let simulation_distance = r.varint()?;
            let reduced_debug = r.bool()?;
            let enable_respawn_screen = r.bool()?;
            let is_debug = r.bool()?;
            let is_flat = r.bool()?;
            let death_location = if r.bool()? {
                Some((r.identifier()?, r.position()?))
            } else {
                None
            };
            let portal_cooldown = r.varint()?;
            Packet::JoinGame(Box::new(JoinGame {
                entity_id,
                hardcore,
                gamemode,
                previous_gamemode,
                dimension_names,
                registry_codec,
                dimension_type,
                dimension_name,
                hashed_seed,
                max_players,
                view_distance,
                simulation_distance,
                reduced_debug,
                enable_respawn_screen,
                is_debug,
                is_flat,
                death_location,
                portal_cooldown,
            }))
        }
        clientbound::play::CHUNK_DATA_AND_UPDATE_LIGHT => {
            Packet::ChunkData(Box::new(decode_chunk_packet(&mut r, section_count)?))
        }
        clientbound::play::UNLOAD_CHUNK => Packet::UnloadChunk {
            x: r.i32()?,
            z: r.i32()?,
        },
        clientbound::play::BLOCK_UPDATE => {
            let (x, y, z) = r.position()?;
            Packet::BlockUpdate {
                x,
                y,
                z,
                state: r.varint()? as u16,
            }
        }
        clientbound::play::UPDATE_SECTION_BLOCKS => {
            let (section, updates) = decode_section_blocks(&mut r)?;
            Packet::SectionBlocks { section, updates }
        }
        clientbound::play::KEEP_ALIVE => Packet::KeepAlive(r.i64()?),
        clientbound::play::PING => Packet::Ping(r.i32()?),
        clientbound::play::SYSTEM_CHAT_MESSAGE => {
            let msg = read_chat(&mut r, false, None)?;
            let overlay = r.remaining() > 0 && r.bool()?;
            Packet::Chat(ChatMessage { overlay, ..msg })
        }
        clientbound::play::PLAYER_CHAT_MESSAGE => {
            let sender = r.u128()?;
            let _index = r.varint()?;
            if r.bool()? {
                r.take(256)?;
            }
            let message = r.string()?;
            // The rest of the packet (signatures, chat type) is only relevant
            // for verification, which we do not implement; keep the text.
            let raw = json_quote(&message);
            Packet::Chat(ChatMessage::from_json(raw, false, Some(sender)))
        }
        clientbound::play::DISGUISED_CHAT_MESSAGE => {
            // Chat message (String) + chat type (VarInt) + sender name (Chat)
            let _msg = r.string()?;
            let _chat_type = r.varint()?;
            let name = read_chat(&mut r, false, None)?;
            Packet::Chat(name)
        }
        clientbound::play::PLAYER_INFO_UPDATE => Packet::PlayerInfoUpdate(parse_player_info(&mut r)?),
        clientbound::play::PLAYER_INFO_REMOVE => {
            let n = r.varint()?;
            let mut uuids = Vec::new();
            for _ in 0..n.max(0) {
                uuids.push(r.u128()?);
            }
            Packet::PlayerInfoRemove(uuids)
        }
        clientbound::play::SYNCHRONIZE_PLAYER_POSITION => Packet::PlayerPosition {
            x: r.f64()?,
            y: r.f64()?,
            z: r.f64()?,
            yaw: r.f32()?,
            pitch: r.f32()?,
            flags: r.u8()?,
            teleport_id: r.varint()?,
            dismount: r.remaining() > 0 && r.peek()[0] != 0,
        },
        clientbound::play::PLAYER_ABILITIES => Packet::Abilities {
            flags: r.u8()?,
            flying_speed: r.f32()?,
            fov_modifier: r.f32()?,
        },
        clientbound::play::SET_HEALTH => Packet::SetHealth {
            health: r.f32()?,
            food: r.varint()?,
            saturation: r.f32()?,
        },
        clientbound::play::SET_EXPERIENCE => Packet::SetExperience {
            progress: r.f32()?,
            level: r.varint()?,
            total: r.varint()?,
        },
        clientbound::play::SET_CENTER_CHUNK => Packet::SetCenterChunk {
            x: r.varint()?,
            z: r.varint()?,
        },
        clientbound::play::SET_RENDER_DISTANCE => Packet::SetRenderDistance(r.varint()?),
        clientbound::play::SET_DEFAULT_SPAWN_POSITION => {
            let (x, y, z) = r.position()?;
            Packet::SetDefaultSpawn {
                x,
                y,
                z,
                angle: r.f32()?,
            }
        }
        clientbound::play::GAME_EVENT => Packet::GameEvent {
            event: r.u8()?,
            value: r.f32()?,
        },
        clientbound::play::UPDATE_TIME => Packet::UpdateTime {
            world_age: r.i64()?,
            time_of_day: r.i64()?,
        },
        clientbound::play::SPAWN_ENTITY => {
            let entity_id = r.varint()?;
            let uuid = r.u128()?;
            let kind = r.varint()?;
            let (x, y, z) = (r.f64()?, r.f64()?, r.f64()?);
            let pitch = r.angle()?;
            let yaw = r.angle()?;
            let head_yaw = r.angle()?;
            let data = r.varint()?;
            let velocity = (r.i16()?, r.i16()?, r.i16()?);
            let _ = data;
            Packet::SpawnEntity(Box::new(SpawnEntity {
                entity_id,
                uuid,
                kind,
                x,
                y,
                z,
                pitch,
                yaw,
                head_yaw,
                velocity,
            }))
        }
        clientbound::play::SPAWN_PLAYER => Packet::SpawnPlayer(Box::new(SpawnPlayer {
            entity_id: r.varint()?,
            uuid: r.u128()?,
            x: r.f64()?,
            y: r.f64()?,
            z: r.f64()?,
            yaw: r.angle()?,
            pitch: r.angle()?,
        })),
        clientbound::play::UPDATE_ENTITY_POSITION
        | clientbound::play::UPDATE_ENTITY_POSITION_AND_ROTATION
        | clientbound::play::UPDATE_ENTITY_ROTATION => {
            let entity_id = r.varint()?;
            let with_delta = id != clientbound::play::UPDATE_ENTITY_ROTATION;
            let with_rot = id != clientbound::play::UPDATE_ENTITY_POSITION;
            let (dx, dy, dz) = if with_delta {
                (r.i16()?, r.i16()?, r.i16()?)
            } else {
                (0, 0, 0)
            };
            let (yaw, pitch) = if with_rot {
                (Some(r.angle()?), Some(r.angle()?))
            } else {
                (None, None)
            };
            Packet::EntityPosition {
                entity_id,
                dx,
                dy,
                dz,
                yaw,
                pitch,
                on_ground: r.bool()?,
            }
        }
        clientbound::play::TELEPORT_ENTITY => Packet::TeleportEntity {
            entity_id: r.varint()?,
            x: r.f64()?,
            y: r.f64()?,
            z: r.f64()?,
            yaw: r.angle()?,
            pitch: r.angle()?,
            on_ground: r.bool()?,
        },
        clientbound::play::SET_ENTITY_VELOCITY => Packet::EntityVelocity {
            entity_id: r.varint()?,
            velocity: (r.i16()?, r.i16()?, r.i16()?),
        },
        clientbound::play::REMOVE_ENTITIES => {
            let n = r.varint()?;
            let mut ids = Vec::new();
            for _ in 0..n.max(0) {
                ids.push(r.varint()?);
            }
            Packet::RemoveEntities(ids)
        }
        clientbound::play::SET_HELD_ITEM => Packet::SetHeldItem(r.i8()?),
        clientbound::play::SET_EQUIPMENT => {
            let entity_id = r.varint()?;
            let mut slots = Vec::new();
            loop {
                let raw = r.u8()?;
                let slot = raw & 0x7F;
                let (item_id, count) = read_slot(&mut r)?;
                slots.push((slot, item_id, count));
                if raw & 0x80 == 0 {
                    break;
                }
            }
            Packet::SetEquipment { entity_id, slots }
        }
        clientbound::play::SET_CONTAINER_CONTENT => {
            let window_id = r.u8()?;
            let state_id = r.varint()?;
            let n = r.varint()?;
            let mut slots = Vec::new();
            for _ in 0..n.max(0) {
                slots.push(read_slot(&mut r)?);
            }
            let carried = read_slot(&mut r)?;
            Packet::WindowItems {
                window_id,
                state_id,
                slots,
                carried,
            }
        }
        clientbound::play::SET_CONTAINER_SLOT => {
            let window_id = r.u8()?;
            let state_id = r.varint()?;
            let slot = r.i16()?;
            let (item_id, count) = read_slot(&mut r)?;
            Packet::SetContainerSlot {
                window_id,
                state_id,
                slot,
                item_id,
                count,
            }
        }
        clientbound::play::OPEN_SCREEN => {
            let window_id = r.u8()?;
            let menu_type = r.varint()?;
            let title = read_chat(&mut r, false, None)?.plain;
            Packet::OpenScreen {
                window_id,
                menu_type,
                title,
            }
        }
        clientbound::play::CLOSE_CONTAINER => Packet::CloseContainer(r.u8()?),
        clientbound::play::PLUGIN_MESSAGE => Packet::PluginMessage {
            channel: r.identifier()?,
            data: r.rest().to_vec(),
        },
        clientbound::play::RESPAWN => {
            let dimension_type = r.identifier()?;
            let dimension_name = r.identifier()?;
            let hashed_seed = r.i64()?;
            let gamemode = r.u8()?;
            let _previous = r.i8()?;
            let is_debug = r.bool()?;
            let is_flat = r.bool()?;
            // 1.20.1 adds optional death location and portal cooldown.
            // Skip them — we don't use them, but must consume the bytes so
            // that no trailing data confuses later parsing.
            if r.remaining() > 0 {
                let has_death = r.bool()?;
                if has_death {
                    let _death_dim = r.identifier()?;
                    let _death_pos = r.position()?;
                }
            }
            if r.remaining() > 0 {
                let _portal_cooldown = r.varint()?;
            }
            Packet::Respawn {
                dimension_type,
                dimension_name,
                hashed_seed,
                gamemode,
                is_debug,
                is_flat,
            }
        }
        clientbound::play::FEATURE_FLAGS => {
            let n = r.varint()?;
            let mut flags = Vec::new();
            for _ in 0..n.max(0) {
                flags.push(r.identifier()?);
            }
            Packet::FeatureFlags(flags)
        }
        clientbound::play::SERVER_DATA => {
            let motd = read_chat(&mut r, false, None)?.plain;
            Packet::ServerData { motd }
        }
        clientbound::play::ACKNOWLEDGE_BLOCK_CHANGE => Packet::Acknowledgement(r.varint()?),
        clientbound::play::RESOURCE_PACK => {
            let uuid = r.u128()?;
            let url = r.string()?;
            // hash: string; forced: bool; prompt: optional chat — all skipped;
            // we decline immediately either way
            Packet::ResourcePack { uuid, url }
        }
        clientbound::play::SET_HEAD_ROTATION => Packet::SetHeadRotation {
            entity_id: r.varint()?,
            head_yaw: r.angle()?,
        },
        clientbound::play::ENTITY_EVENT => Packet::EntityEvent {
            entity_id: r.i32()?,
            status: r.i8()?,
        },
        clientbound::play::CHANGE_DIFFICULTY => Packet::ChangeDifficulty {
            difficulty: r.u8()?,
            locked: r.bool()?,
        },
        clientbound::play::EXPLOSION => {
            let (x, y, z) = (r.f32()? as f64, r.f32()? as f64, r.f32()? as f64);
            // The packet carries float velocities in 1.20.1 (not i16 like
            // EntityVelocity). Read them as f32 then widen.
            let (vx, vy, vz) = (r.f32()?, r.f32()?, r.f32()?);
            let count = r.i32()?.max(0) as usize;
            let mut records = Vec::with_capacity(count);
            for _ in 0..count {
                records.push((r.i8()?, r.i8()?, r.i8()?));
            }
            Packet::Explosion {
                x,
                y,
                z,
                velocity: (vx, vy, vz),
                records,
            }
        }
        clientbound::play::SET_ENTITY_METADATA => {
            // The metadata wire format is baroque (type-tagged values, some of
            // them with NBT, Slot or Position sub-reads) and varies per entity
            // kind. We don't render nametags or entity-held items yet, so just
            // consume the whole trailing blob as raw bytes.
            let entity_id = r.varint()?;
            let bytes = r.rest().to_vec();
            Packet::SetEntityMetadata { entity_id, _bytes: bytes }
        }
        clientbound::play::CHUNK_BIOMES => {
            // The packet carries one or more chunk-column biome payloads,
            // each prefixed by a chunk coordinate pair and an unknown number
            // of light/heightmap/buffer bytes.  Consume the whole payload
            // opaquely so we stay in sync with the stream.
            let bytes = data.to_vec();
            Packet::ChunkBiomes { _bytes: bytes }
        }
        clientbound::play::PICKUP_ITEM => {
            let collected_id = r.varint()?;
            let collector_id = r.varint()?;
            let amount = r.varint()?;
            Packet::PickupItem {
                collected_id,
                collector_id,
                amount,
            }
        }
                clientbound::play::ENTITY_ANIMATION => {
            let entity_id = r.varint()?;
            let animation = r.u8()?;
            Packet::EntityAnimation {
                entity_id,
                animation,
            }
        }
        clientbound::play::SET_BLOCK_DESTROY_STAGE => {
            let entity_id = r.varint()?;
            let (x, y, z) = r.position()?;
            let stage = r.u8()?;
            Packet::SetBlockDestroyStage {
                entity_id,
                x,
                y,
                z,
                stage,
            }
        }
        clientbound::play::WORLD_EVENT => {
            let event_id = r.i32()?;
            let (x, y, z) = r.position()?;
            let data = r.i32()?;
            let disable_relative_volume = if r.remaining() > 0 {
                r.bool()?
            } else {
                false
            };
            Packet::WorldEvent {
                event_id,
                x,
                y,
                z,
                data,
                disable_relative_volume,
            }
        }
        clientbound::play::ENTITY_SOUND_EFFECT => {
            let sound_id = r.varint()?;
            let sound_category = r.varint()?;
            let entity_id = r.varint()?;
            let volume = r.f32()?;
            let pitch = r.f32()?;
            Packet::EntitySoundEffect {
                sound_id,
                sound_category,
                entity_id,
                volume,
                pitch,
            }
        }
        clientbound::play::SOUND_EFFECT => {
            let sound_id = r.varint()?;
            let sound_category = r.varint()?;
            let x = r.i32()?;
            let y = r.i32()?;
            let z = r.i32()?;
            let volume = r.f32()?;
            let pitch = r.f32()?;
            Packet::SoundEffect {
                sound_id,
                sound_category,
                x,
                y,
                z,
                volume,
                pitch,
            }
        }
        clientbound::play::UPDATE_ATTRIBUTES => {
            let entity_id = r.varint()?;
            let count = r.varint()?;
            let mut attributes = Vec::with_capacity(count.max(0) as usize);
            for _ in 0..count {
                let key = r.string()?;
                let base = r.f64()?;
                let mcount = r.varint()?;
                let mut modifiers = Vec::with_capacity(mcount.max(0) as usize);
                for _ in 0..mcount {
                    modifiers.push((r.u128()?, r.f64()?, r.varint()?));
                }
                attributes.push(AttributeUpdate { key, base, modifiers });
            }
            Packet::UpdateAttributes { entity_id, attributes }
        }
        other => Packet::Unknown {
            id: other,
            data: data.to_vec(),
        },
    })
}

/// Read a chat component.  In 1.20.1 this is always a JSON string; the `overlay`
/// hint distinguishes action-bar messages from regular chat.
fn read_chat(r: &mut Reader, overlay: bool, sender: Option<u128>) -> Result<ChatMessage> {
    let raw = r.string()?;
    Ok(ChatMessage::from_json(raw, overlay, sender))
}

fn json_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    Json::write_string(&mut out, s);
    out
}

fn parse_player_info(r: &mut Reader) -> Result<PlayerInfoUpdate> {
    let actions = r.u8()?;
    let n = r.varint()?;
    if n < 0 || n > 4096 {
        return err(format!("implausible player info count {n}"));
    }
    let mut entries = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let mut e = PlayerInfoEntry {
            uuid: r.u128()?,
            ..Default::default()
        };
        if actions & 0x01 != 0 {
            // Since 1.19.3 the "add player" action carries the profile only:
            // game mode, latency, listed and display name are separate actions.
            e.name = Some(r.string()?);
            let props = r.varint()?;
            for _ in 0..props.max(0) {
                let _name = r.string()?;
                let _value = r.string()?;
                if r.bool()? {
                    let _sig = r.string()?;
                }
            }
        }
        if actions & 0x02 != 0 {
            // initialize chat: optional session data
            if r.bool()? {
                let _session_uuid = r.u128()?;
                let _expires = r.i64()?;
                let _key_len = r.varint()?;
                let key = r.varint()?;
                r.take(key.max(0) as usize)?;
                let sig = r.varint()?;
                r.take(sig.max(0) as usize)?;
            }
        }
        if actions & 0x04 != 0 {
            e.gamemode = Some(r.varint()? as u8);
        }
        if actions & 0x08 != 0 {
            e.listed = Some(r.bool()?);
        }
        if actions & 0x10 != 0 {
            e.latency = Some(r.varint()?);
        }
        if actions & 0x20 != 0 {
            e.display_name = if r.bool()? {
                Some(read_chat(r, false, None)?.plain)
            } else {
                None
            };
        }
        if actions & 0x40 != 0 {
            // list order is a VarInt priority, not a bool
            let _order = r.varint()?;
        }
        if actions & 0x80 != 0 {
            // "update hat" only exists in 1.19.3; tolerate it in case a
            // server still sends it
            let _ = r.bool()?;
        }
        entries.push(e);
    }
    Ok(PlayerInfoUpdate { actions, entries })
}

/// A `Server List Ping` response.
#[derive(Clone, Debug, Default)]
pub struct StatusResponse {
    pub version_name: String,
    pub protocol: i32,
    pub players_online: i32,
    pub players_max: i32,
    pub description: String,
    pub favicon: Option<String>,
    pub raw: String,
    /// Round-trip time of the status ping, in milliseconds.  Set by the pinger;
    /// `None` for responses constructed without a live round trip.
    pub latency_ms: Option<u64>,
}

impl StatusResponse {
    pub fn parse(json: &str) -> Result<StatusResponse> {
        let v = Json::parse(json).map_err(|e| ProtoError(e.to_string()))?;
        Ok(StatusResponse {
            version_name: v
                .path("version.name")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            protocol: v.path("version.protocol").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
            players_online: v
                .path("players.online")
                .and_then(|x| x.as_i64())
                .unwrap_or(0) as i32,
            players_max: v.path("players.max").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
            description: v
                .path("description")
                .map(|d| d.to_plain_text())
                .unwrap_or_default(),
            favicon: v.path("favicon").and_then(|x| x.as_str()).map(|s| s.to_string()),
            raw: json.to_string(),
            latency_ms: None,
        })
    }
}

/// Dimension metadata keyed by name, built from the registry codec.
pub fn parse_biome_registry(codec: &Tag) -> BTreeMap<i32, String> {
    let mut out = BTreeMap::new();
    if let Some(list) = codec.path("minecraft:worldgen/biome/value").and_then(|t| t.as_list()) {
        for entry in list {
            let name = entry.path("name").and_then(|t| t.as_str()).unwrap_or("");
            let id = entry.path("id").and_then(|t| t.as_i64()).unwrap_or(-1) as i32;
            if id >= 0 {
                out.insert(id, name.trim_start_matches("minecraft:").to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use menace_nbt::Tag;

    #[test]
    fn end_dimension_without_registry_uses_end_bounds() {
        let game = JoinGame {
            entity_id: 1,
            hardcore: false,
            gamemode: 0,
            previous_gamemode: -1,
            dimension_names: vec!["minecraft:auth_void_end".into()],
            registry_codec: Tag::Compound(Default::default()),
            dimension_type: "the_end".into(),
            dimension_name: "minecraft:auth_void_end".into(),
            hashed_seed: 0,
            max_players: 20,
            view_distance: 8,
            simulation_distance: 8,
            reduced_debug: false,
            enable_respawn_screen: true,
            is_debug: false,
            is_flat: false,
            death_location: None,
            portal_cooldown: 0,
        };
        let dim = game.dimension();
        assert_eq!((dim.min_y, dim.height), (0, 256));
        assert_eq!(dim.section_count(), 16);
    }

    /// A join whose dimension type is missing from the (translated) registry
    /// codec must fall back to vanilla-overworld bounds —64..320.  The old
    /// 0..256 guess shifted every block lookup by 64 and blanked out servers
    /// behind ViaVersion (Knight lobi rendered as pure air).
    #[test]
    fn unknown_dimension_type_falls_back_to_overworld_bounds() {
        let game = JoinGame {
            entity_id: 1,
            hardcore: false,
            gamemode: 0,
            previous_gamemode: -1,
            dimension_names: vec!["overworld".into()],
            registry_codec: Tag::Compound(Default::default()),
            dimension_type: "minecraft:some_custom_dimension".into(),
            dimension_name: "overworld".into(),
            hashed_seed: 0,
            max_players: 20,
            view_distance: 8,
            simulation_distance: 8,
            reduced_debug: false,
            enable_respawn_screen: true,
            is_debug: false,
            is_flat: false,
            death_location: None,
            portal_cooldown: 0,
        };
        let dim = game.dimension();
        assert_eq!(dim.min_y, -64);
        assert_eq!(dim.height, 384);
        assert_eq!(dim.section_count(), 24);
    }

    /// Bytes captured from a vanilla 1.20.1 server for our own join:
    /// actions 0x3f (add player, chat, game mode, listed, latency, display
    /// name), one entry, creative (1), listed, 0 ms, no display name.
    ///
    /// The point of this test: since 1.19.3 `add player` carries **only** the
    /// profile (name + properties). Game mode and latency are their own
    /// actions — getting that wrong runs the reader out of bytes on a real
    /// server, and the packet is dropped silently.
    const PLAYER_INFO_REAL: &[u8] = &[
        0x3f, 0x01, // actions, one entry
        0x30, 0x5d, 0x93, 0xd5, 0xa7, 0x69, 0x39, 0xb9, 0x9b, 0x1c, 0xd4, 0x30, 0x58, 0x12, 0xd4,
        0x89, // uuid
        0x07, b'M', b'e', b'n', b'a', b'c', b'e', b'8', // name
        0x00, // no properties
        0x00, // no chat session
        0x01, // game mode: creative
        0x01, // listed
        0x00, // latency: 0 ms
        0x00, // no display name
    ];

    #[test]
    fn player_info_update_from_a_real_server() {
        let packet = play_packet(clientbound::play::PLAYER_INFO_UPDATE, PLAYER_INFO_REAL, 24)
            .expect("real 0x3A payload must parse");
        match packet {
            Packet::PlayerInfoUpdate(update) => {
                assert_eq!(update.actions, 0x3f);
                assert_eq!(update.entries.len(), 1);
                let entry = &update.entries[0];
                assert_eq!(entry.name.as_deref(), Some("Menace8"));
                assert_eq!(entry.gamemode, Some(1));
                assert_eq!(entry.listed, Some(true));
                assert_eq!(entry.latency, Some(0));
                assert_eq!(entry.display_name, None);
            }
            other => panic!("expected PlayerInfoUpdate, got {}", other.name()),
        }
    }

    #[test]
    fn player_info_update_single_action_only_touches_its_field() {
        // A latency-only update must not need any other field to be present.
        let mut payload = vec![0x10, 0x01];
        payload.extend_from_slice(&[0x11; 16]);
        payload.push(0x2a); // latency 42
        match play_packet(clientbound::play::PLAYER_INFO_UPDATE, &payload, 24) {
            Ok(Packet::PlayerInfoUpdate(update)) => {
                assert_eq!(update.entries[0].latency, Some(42));
                assert_eq!(update.entries[0].name, None);
                assert_eq!(update.entries[0].gamemode, None);
            }
            other => panic!("expected PlayerInfoUpdate, got {other:?}"),
        }
        // An empty list (what the server sends before anyone is listed) parses.
        match play_packet(clientbound::play::PLAYER_INFO_UPDATE, &[0x01, 0x00], 24) {
            Ok(Packet::PlayerInfoUpdate(update)) => assert!(update.entries.is_empty()),
            other => panic!("expected PlayerInfoUpdate, got {other:?}"),
        }
    }

    #[test]
    fn decode_set_equipment_multiple_slots() {
        let mut w = crate::buf::Writer::new();
        w.varint(42)
            .u8(5 | 0x80) // helmet, more follow
            .bool(true)
            .varint(782)
            .i8(1)
            .u8(0) // TAG_End (no NBT)
            .u8(2) // boots, last entry
            .bool(false);
        match play_packet(clientbound::play::SET_EQUIPMENT, w.buf.as_slice(), 24) {
            Ok(Packet::SetEquipment { entity_id, slots }) => {
                assert_eq!(entity_id, 42);
                assert_eq!(slots, vec![(5, 782, 1), (2, 0, 0)]);
            }
            other => panic!("expected SetEquipment, got {other:?}"),
        }
    }
}

/// One inventory `Slot` as sent on the wire: a present flag, then (when
/// present) the item id, the count and an optional NBT tag.  Returns
/// `(item id, count)`, and `(0, 0)` for an empty slot.
///
/// The NBT is *skipped*, not decoded: we only care about item id and count,
/// and servers routinely ship item tags whose strings are not valid UTF-8
/// (legacy encodings in custom-item lore).  Vanilla tolerates those bytes;
/// a `String::from_utf8` on them would fail the whole packet.
fn read_slot(r: &mut Reader<'_>) -> Result<(i32, i8)> {
    if !r.bool()? {
        return Ok((0, 0));
    }
    let item_id = r.varint()?;
    let count = r.i8()?;
    // NBT follows; TAG_End (0x00) means there is none.
    if r.peek().first() == Some(&0) {
        r.u8()?;
    } else {
        skip_nbt_root(r)?;
    }
    Ok((item_id, count))
}

/// Skip a full NBT root tag (tag byte, root name, payload) without decoding.
fn skip_nbt_root(r: &mut Reader<'_>) -> Result<()> {
    let tag = r.u8()?;
    if tag == 0 {
        return Ok(()); // bare TAG_End: no payload
    }
    let name_len = r.i16()?;
    if name_len > 0 {
        r.take(name_len as usize)?;
    }
    skip_nbt_payload(r, tag, 0)
}

/// Skip the payload of one NBT tag.  `tag` is the already-read type byte.
fn skip_nbt_payload(r: &mut Reader<'_>, tag: u8, depth: u32) -> Result<()> {
    if depth > 512 {
        return err("nbt nested too deeply");
    }
    match tag {
        1 => {
            r.take(1)?;
        }
        2 => {
            r.take(2)?;
        }
        3 | 5 => {
            r.take(4)?;
        }
        4 | 6 => {
            r.take(8)?;
        }
        7 => {
            let n = r.i32()?;
            if n < 0 {
                return err("negative array length");
            }
            r.take(n as usize)?;
        }
        8 => {
            // strings are opaque bytes here — no UTF-8 validation on purpose
            let n = r.i16()?;
            if n < 0 {
                return err("negative string length");
            }
            r.take(n as usize)?;
        }
        9 => {
            let inner = r.u8()?;
            let n = r.i32()?;
            if n < 0 {
                return err("negative list length");
            }
            if inner == 0 {
                return Ok(()); // "end" element type: nothing follows
            }
            for _ in 0..n {
                skip_nbt_payload(r, inner, depth + 1)?;
            }
        }
        10 => {
            loop {
                let t = r.u8()?;
                if t == 0 {
                    return Ok(());
                }
                let name_len = r.i16()?;
                if name_len > 0 {
                    r.take(name_len as usize)?;
                }
                skip_nbt_payload(r, t, depth + 1)?;
            }
        }
        11 => {
            let n = r.i32()?;
            if n < 0 {
                return err("negative array length");
            }
            r.take(n as usize * 4)?;
        }
        12 => {
            let n = r.i32()?;
            if n < 0 {
                return err("negative array length");
            }
            r.take(n as usize * 8)?;
        }
        other => return err(format!("unknown nbt tag type {other}")),
    }
    Ok(())
}
