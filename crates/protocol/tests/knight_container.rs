//! Regression test with REAL production bytes: a `Set Container Content`
//! packet captured from Knight Network's skyblock backend.  Its item NBT
//! contains strings that are not valid UTF-8 (legacy-encoded Turkish text in
//! custom item lore), which used to fail the whole packet and get the client
//! disconnected mid server-switch.  The parser must skip item NBT opaquely
//! and consume every byte.

use menace_protocol::{packets::play_packet, Packet};

#[test]
fn knight_container_content_parses() {
    let body = include_bytes!("knight_container_content.bin");
    let packet = play_packet(0x12, body, 24).expect("packet must parse");
    match packet {
        Packet::WindowItems { window_id, slots, .. } => {
            assert_eq!(window_id, 0);
            // 46 slots were sent, 15 of them carrying items
            assert_eq!(slots.len(), 46);
            let filled = slots.iter().filter(|&&(item, _)| item != 0).count();
            assert_eq!(filled, 15, "expected the 15 filled slots");
            // hotbar slots 36-44 are the hub items
            assert!(slots[36..45].iter().any(|&(item, _)| item != 0));
        }
        other => panic!("expected WindowItems, got {:?}", other.name()),
    }
}
