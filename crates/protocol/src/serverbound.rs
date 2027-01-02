//! Builders for the packets a client sends.
//!
//! Each function returns `(packet_id, payload)` so the caller can hand it to
//! `Connection::write_packet`.  Keeping them here (rather than on the bot) means
//! the library user can compose raw packets too.

use crate::buf::Writer;
use crate::ids::serverbound;

pub type Built = (i32, Vec<u8>);

fn finish(w: Writer, id: i32) -> Built {
    (id, w.into_inner())
}

/// Handshake: tells the server which protocol version and state we want.
pub fn handshake(protocol: i32, host: &str, port: u16, next_state: i32) -> Built {
    let mut w = Writer::new();
    w.varint(protocol).string(host).u16(port).varint(next_state);
    finish(w, serverbound::handshake::HANDSHAKE)
}

pub fn status_request() -> Built {
    (serverbound::status::STATUS_REQUEST, Vec::new())
}

pub fn ping_request(payload: i64) -> Built {
    let mut w = Writer::new();
    w.i64(payload);
    finish(w, serverbound::status::PING_REQUEST)
}

pub fn login_start(username: &str, uuid: Option<u128>) -> Built {
    let mut w = Writer::new();
    w.string(username);
    match uuid {
        Some(id) => {
            w.bool(true).u128(id);
        }
        None => {
            w.bool(false);
        }
    }
    finish(w, serverbound::login::LOGIN_START)
}

pub fn encryption_response(encrypted_secret: &[u8], encrypted_token: &[u8]) -> Built {
    let mut w = Writer::new();
    w.byte_array(encrypted_secret).byte_array(encrypted_token);
    finish(w, serverbound::login::ENCRYPTION_RESPONSE)
}

/// `Resource Pack` status answer.  Result codes are the documented ones
/// (0 declined, 2 accepted, 3 loaded).  Menace normally sends nothing at
/// all — see the pack-mode note in the bot crate.
pub fn resource_pack_response(uuid: u128, result: i32) -> Built {
    let mut w = Writer::new();
    w.u128(uuid).varint(result);
    finish(w, serverbound::play::RESOURCE_PACK)
}

pub fn login_plugin_response(message_id: i32, data: Option<&[u8]>) -> Built {
    let mut w = Writer::new();
    w.varint(message_id);
    match data {
        Some(d) => {
            w.bool(true).bytes(d);
        }
        None => {
            w.bool(false);
        }
    }
    finish(w, serverbound::login::LOGIN_PLUGIN_RESPONSE)
}

pub struct ClientInformation {
    pub locale: String,
    pub view_distance: i8,
    pub chat_mode: i32,
    pub chat_colors: bool,
    pub skin_parts: u8,
    pub main_hand: i32,
    pub text_filtering: bool,
    pub allow_listings: bool,
}

impl Default for ClientInformation {
    fn default() -> Self {
        ClientInformation {
            locale: "en_us".into(),
            view_distance: 8,
            chat_mode: 0,
            chat_colors: true,
            skin_parts: 0x7F,
            main_hand: 1,
            text_filtering: false,
            allow_listings: true,
        }
    }
}

pub fn client_information(info: &ClientInformation) -> Built {
    let mut w = Writer::new();
    w.string(&info.locale)
        .i8(info.view_distance)
        .varint(info.chat_mode)
        .bool(info.chat_colors)
        .u8(info.skin_parts)
        .varint(info.main_hand)
        .bool(info.text_filtering)
        .bool(info.allow_listings);
    finish(w, serverbound::play::CLIENT_INFORMATION)
}

pub fn keep_alive(id: i64) -> Built {
    let mut w = Writer::new();
    w.i64(id);
    finish(w, serverbound::play::KEEP_ALIVE)
}

/// `Player Input`: the seven movement keys as separate booleans
/// (forward, backward, left, right, jump, sneak, sprint) — that is the
/// 1.20.1 (763) wire format; the single-byte bitfield arrived in
/// 1.21.4, and ViaVersion translates booleans -> bitfield for newer
/// backends.  Sending the bitfield byte to a 763-format reader overruns
/// the packet and ViaVersion kicks with a DecoderException (observed
/// live).  `flags` here is our internal bit order (bit0 forward ...
/// bit6 sprint), expanded to booleans.  Vanilla sends this whenever the
/// key state changes; modern anticheats (Grim on 1.21 backends)
/// simulate movement from exactly these bits.
pub fn player_input(flags: i32) -> Built {
    let mut w = Writer::new();
    for bit in 0..7 {
        w.bool(flags & (1 << bit) != 0);
    }
    finish(w, serverbound::play::PLAYER_INPUT)
}

pub fn pong(id: i32) -> Built {
    let mut w = Writer::new();
    w.i32(id);
    finish(w, serverbound::play::PONG)
}

pub fn confirm_teleportation(teleport_id: i32) -> Built {
    let mut w = Writer::new();
    w.varint(teleport_id);
    finish(w, serverbound::play::CONFIRM_TELEPORTATION)
}

pub fn set_player_position(x: f64, y: f64, z: f64, on_ground: bool) -> Built {
    let mut w = Writer::new();
    w.f64(x).f64(y).f64(z).bool(on_ground);
    finish(w, serverbound::play::SET_PLAYER_POSITION)
}

pub fn set_player_position_rotation(
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
    on_ground: bool,
) -> Built {
    let mut w = Writer::new();
    w.f64(x).f64(y).f64(z).f32(yaw).f32(pitch).bool(on_ground);
    finish(w, serverbound::play::SET_PLAYER_POSITION_AND_ROTATION)
}

pub fn set_player_rotation(yaw: f32, pitch: f32, on_ground: bool) -> Built {
    let mut w = Writer::new();
    w.f32(yaw).f32(pitch).bool(on_ground);
    finish(w, serverbound::play::SET_PLAYER_ROTATION)
}

pub fn set_player_on_ground(on_ground: bool) -> Built {
    let mut w = Writer::new();
    w.bool(on_ground);
    finish(w, serverbound::play::SET_PLAYER_ON_GROUND)
}

pub fn chat_message(message: &str) -> Built {
    let mut w = Writer::new();
    w.string(message)
        .i64(now_millis())
        .i64(0) // salt
        .bool(false) // no signature
        .varint(0) // message count
        .bytes(&[0u8; 3]); // acknowledged bitset (20 bits)
    finish(w, serverbound::play::CHAT_MESSAGE)
}

pub fn chat_command(command: &str) -> Built {
    let mut w = Writer::new();
    w.string(command)
        .i64(now_millis())
        .i64(0)
        .bool(false)
        .varint(0)
        .bytes(&[0u8; 3]);
    finish(w, serverbound::play::CHAT_COMMAND)
}

pub fn client_command(action: i32) -> Built {
    let mut w = Writer::new();
    w.varint(action);
    finish(w, serverbound::play::CLIENT_COMMAND)
}

pub fn player_command(entity_id: i32, action: i32, jump_boost: i32) -> Built {
    let mut w = Writer::new();
    w.varint(entity_id).varint(action).varint(jump_boost);
    finish(w, serverbound::play::PLAYER_COMMAND)
}

/// `Player Abilities` — how a client actually turns creative flight on/off.
/// `Player Command` has no flying action in 1.20.1, so this is the only way.
pub fn player_abilities(
    flying: bool,
    allow_flying: bool,
    creative: bool,
    flying_speed: f32,
) -> Built {
    const FLAG_FLYING: u8 = 0x02;
    const FLAG_ALLOW_FLYING: u8 = 0x04;
    const FLAG_CREATIVE: u8 = 0x08;
    let mut flags = 0u8;
    if flying {
        flags |= FLAG_FLYING;
    }
    if allow_flying {
        flags |= FLAG_ALLOW_FLYING;
    }
    if creative {
        flags |= FLAG_CREATIVE;
    }
    let mut w = Writer::new();
    w.u8(flags);
    w.f32(flying_speed);
    w.f32(0.1); // field-of-view modifier
    finish(w, serverbound::play::PLAYER_ABILITIES)
}

pub fn player_action(status: i32, x: i32, y: i32, z: i32, face: i8, sequence: i32) -> Built {
    let mut w = Writer::new();
    w.varint(status)
        .position(x, y, z)
        .i8(face)
        .varint(sequence);
    finish(w, serverbound::play::PLAYER_ACTION)
}

pub fn use_item_on(
    hand: i32,
    x: i32,
    y: i32,
    z: i32,
    face: i32,
    cursor: (f32, f32, f32),
    inside_block: bool,
    sequence: i32,
) -> Built {
    let mut w = Writer::new();
    w.varint(hand)
        .position(x, y, z)
        .varint(face)
        .f32(cursor.0)
        .f32(cursor.1)
        .f32(cursor.2)
        .bool(inside_block)
        .varint(sequence);
    finish(w, serverbound::play::USE_ITEM_ON)
}

pub fn use_item(hand: i32, sequence: i32) -> Built {
    let mut w = Writer::new();
    w.varint(hand).varint(sequence);
    finish(w, serverbound::play::USE_ITEM)
}

pub fn swing_arm(hand: i32) -> Built {
    let mut w = Writer::new();
    w.varint(hand);
    finish(w, serverbound::play::SWING_ARM)
}

/// `Interact`: kind 0 = interact (right-click), 1 = attack, 2 = interact at
/// a position.  `hand` is 0 for the main hand and 1 for the off hand.
pub fn interact(entity_id: i32, kind: i32, target: Option<(f32, f32, f32)>, hand: i32) -> Built {
    let mut w = Writer::new();
    w.varint(entity_id).varint(kind);
    if kind == 2 {
        let t = target.unwrap_or((0.0, 0.0, 0.0));
        w.f32(t.0).f32(t.1).f32(t.2);
    }
    if kind == 0 || kind == 2 {
        w.varint(hand);
    }
    // every variant ends with the "sneaking" flag (1.16+); the server reads
    // past the end of the packet without it, which disconnects the client
    w.bool(false);
    finish(w, serverbound::play::INTERACT)
}

pub fn set_held_item(slot: i16) -> Built {
    let mut w = Writer::new();
    w.i16(slot);
    finish(w, serverbound::play::SET_HELD_ITEM)
}

pub fn plugin_message(channel: &str, data: &[u8]) -> Built {
    let mut w = Writer::new();
    w.identifier(channel).bytes(data);
    finish(w, serverbound::play::PLUGIN_MESSAGE)
}

pub fn teleport_to_entity(uuid: u128) -> Built {
    let mut w = Writer::new();
    w.u128(uuid);
    finish(w, serverbound::play::TELEPORT_TO_ENTITY)
}

pub fn set_creative_mode_slot(slot: i16, clicked_item: &[u8]) -> Built {
    let mut w = Writer::new();
    w.i16(slot).bytes(clicked_item);
    finish(w, serverbound::play::SET_CREATIVE_MODE_SLOT)
}

/// The `Slot` wire format: `present bool, item id VarInt, count i8, NBT`
/// (we always write a bare TAG_End because we do not track item components).
pub fn slot_bytes(item_id: i32, count: i8) -> Vec<u8> {
    let mut w = Writer::new();
    if item_id != 0 && count != 0 {
        w.bool(true).varint(item_id).i8(count).u8(0);
    } else {
        w.bool(false);
    }
    w.into_inner()
}

/// `Click Container` — press a slot in an open window.  Wire order: container
/// id (Byte), state id (VarInt), slot (Short), button (Byte), mode (VarInt),
/// changed slots, carried item.  The container id used to be missing here,
/// which shifted every following field — vanilla servers sometimes reconciled
/// anyway, but ViaVersion (1.20.1 → newer backends) read garbage and kicked
/// the client with a DecoderException on the first click.
/// `changed` is our view of the slots the click affects; `carried` is the
/// stack held on the cursor, if any.
pub fn click_container(
    container_id: i32,
    state_id: i32,
    slot: i16,
    button: i8,
    mode: i32,
    changed: &[(i16, i32, i8)],
    carried: Option<(i32, i8)>,
) -> Built {
    let mut w = Writer::new();
    w.u8(container_id as u8)
        .varint(state_id)
        .i16(slot)
        .i8(button)
        .varint(mode)
        .varint(changed.len() as i32);
    for (position, item_id, count) in changed {
        w.i16(*position).bytes(&slot_bytes(*item_id, *count));
    }
    match carried {
        Some((item_id, count)) => w.bytes(&slot_bytes(item_id, count)),
        None => w.bool(false),
    };
    finish(w, serverbound::play::CLICK_CONTAINER)
}

/// `Close Container` — tell the server a window was closed (the server then
/// confirms with its own `Close Container`).
pub fn close_container(window_id: u8) -> Built {
    let mut w = Writer::new();
    w.u8(window_id);
    finish(w, serverbound::play::CLOSE_CONTAINER)
}

/// `Player Session` — required by vanilla servers on 1.20.1 to fight "chat
/// reporting" problems; we announce an unsupported session.
pub fn player_session(uuid: u128, session: &[u8]) -> Built {
    let mut w = Writer::new();
    w.u128(uuid).bytes(session);
    finish(w, serverbound::play::PLAYER_SESSION)
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buf::Reader;

    #[test]
    fn handshake_layout() {
        let (id, payload) = handshake(763, "localhost", 25565, 2);
        assert_eq!(id, 0x00);
        let mut r = Reader::new(&payload);
        assert_eq!(r.varint().unwrap(), 763);
        assert_eq!(r.string().unwrap(), "localhost");
        assert_eq!(r.u16().unwrap(), 25565);
        assert_eq!(r.varint().unwrap(), 2);
    }

    #[test]
    fn chat_message_has_the_documented_shape() {
        let (id, payload) = chat_message("hello");
        assert_eq!(id, 0x05);
        let mut r = Reader::new(&payload);
        assert_eq!(r.string().unwrap(), "hello");
        assert!(r.i64().unwrap() > 0); // timestamp
        assert_eq!(r.i64().unwrap(), 0); // salt
        assert!(!r.bool().unwrap());
        assert_eq!(r.varint().unwrap(), 0);
        assert_eq!(r.take(3).unwrap().len(), 3);
        assert!(r.is_empty());
    }

    #[test]
    fn player_action_layout() {
        let (id, payload) = player_action(0, 10, 64, -3, 1, 7);
        assert_eq!(id, 0x1D);
        let mut r = Reader::new(&payload);
        assert_eq!(r.varint().unwrap(), 0);
        assert_eq!(r.position().unwrap(), (10, 64, -3));
        assert_eq!(r.i8().unwrap(), 1);
        assert_eq!(r.varint().unwrap(), 7);
        assert!(r.is_empty());
    }

    #[test]
    fn slot_bytes_shape() {
        // present slot: bool, VarInt id, i8 count, TAG_End
        let bytes = slot_bytes(1, 64);
        let mut r = Reader::new(&bytes);
        assert!(r.bool().unwrap());
        assert_eq!(r.varint().unwrap(), 1);
        assert_eq!(r.i8().unwrap(), 64);
        assert_eq!(r.u8().unwrap(), 0);
        assert!(r.is_empty());
        // an empty slot is a single 0 byte
        assert_eq!(slot_bytes(0, 0), vec![0]);
    }

    #[test]
    fn click_container_layout() {
        let (id, payload) = click_container(
            9, // window id
            42, // state id
            -999, // the cursor slot
            0,
            0, // Pickup
            &[(10, 5, 3)],
            Some((7, 12)),
        );
        assert_eq!(id, serverbound::play::CLICK_CONTAINER);
        let mut r = Reader::new(&payload);
        assert_eq!(r.u8().unwrap(), 9); // container id
        assert_eq!(r.varint().unwrap(), 42); // state id
        assert_eq!(r.i16().unwrap(), -999); // slot
        assert_eq!(r.i8().unwrap(), 0); // button
        assert_eq!(r.varint().unwrap(), 0); // mode
        assert_eq!(r.varint().unwrap(), 1); // changed slot count
        assert_eq!(r.i16().unwrap(), 10); // changed slot position
        assert!(r.bool().unwrap()); // changed slot present
        assert_eq!(r.varint().unwrap(), 5);
        assert_eq!(r.i8().unwrap(), 3);
        assert_eq!(r.u8().unwrap(), 0); // TAG_End
        assert!(r.bool().unwrap()); // carried item present
        assert_eq!(r.varint().unwrap(), 7);
        assert_eq!(r.i8().unwrap(), 12);
        assert_eq!(r.u8().unwrap(), 0); // TAG_End
        assert!(r.is_empty());
    }

    #[test]
    fn close_container_layout() {
        let (id, payload) = close_container(2);
        assert_eq!(id, serverbound::play::CLOSE_CONTAINER);
        assert_eq!(payload, vec![2]);
    }
}
