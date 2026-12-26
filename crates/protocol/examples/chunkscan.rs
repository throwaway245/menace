//! Debug helper: log every play-state packet and sanity-check chunk bodies.
//!
//! ```text
//! cargo run -p menace-protocol --example chunkscan -- 127.0.0.1:25565 Menace 15
//! ```
use std::time::{Duration, Instant};

use menace_protocol::{conn::Connection, serverbound as sb, ProtocolVersion};

fn main() {
    let addr = std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1:25565".into());
    let user = std::env::args().nth(2).unwrap_or_else(|| "Menace".into());
    let secs: u64 = std::env::args().nth(3).and_then(|s| s.parse().ok()).unwrap_or(10);

    let mut conn = Connection::connect(addr.as_str(), Duration::from_secs(10)).unwrap();
    let (id, payload) = sb::handshake(ProtocolVersion::V1_20_1.number(), "localhost", 25565, 2);
    conn.write_packet(id, &payload).unwrap();
    let (id, payload) = sb::login_start(&user, None);
    conn.write_packet(id, &payload).unwrap();
    conn.set_read_timeout(Some(Duration::from_millis(500))).unwrap();

    let deadline = Instant::now() + Duration::from_secs(secs + 20);
    let mut n = 0;
    let mut play = false;
    while Instant::now() < deadline {
        let Ok(body) = conn.read_packet() else { continue };
        n += 1;
        let Ok((pid, used)) = menace_protocol::buf::read_varint(&body) else {
            println!("pkt #{n}: bad header");
            continue;
        };
        let data = &body[used..];
        if !play {
            println!("login pkt #{n} id=0x{pid:02X} len={}", data.len());
            if pid == 0x03 {
                let (threshold, _) = menace_protocol::buf::read_varint(data).unwrap();
                println!("--- compression threshold {threshold} ---");
                conn.set_compression(threshold);
            }
            if pid == 0x02 {
                play = true;
                println!("--- play state ---");
            }
            continue;
        }
        let head = &data[..data.len().min(12)];
        println!("pkt #{n} id=0x{pid:02X} len={:>7} head={:02x?}", data.len(), head);
        if pid == 0x24 {
            let ok = data.len() > 8 && data[8] == 0x0A;
            println!(
                "   chunk cx={} cz={} nbt_tag_at_8={} {}",
                i32::from_be_bytes([data[0], data[1], data[2], data[3]]),
                i32::from_be_bytes([data[4], data[5], data[6], data[7]]),
                data[8],
                if ok { "" } else { "  <-- NOT A CHUNK!" }
            );
        }
        if pid == 0x24 {
            let mut r = menace_protocol::buf::Reader::new(&body[used..]);
            match menace_protocol::chunk::decode_chunk_packet(&mut r, 24) {
                Ok(c) => {
                    println!("   decoded ok: {} sections, {} block entities", c.sections.len(), c.block_entities.len());
                    if std::env::var_os("MENACE_DUMP_GOOD").is_some() {
                        std::fs::write("/tmp/menace-goodchunk.bin", &body[used..]).ok();
                    }
                }
                Err(e) => {
                    let path = format!("/tmp/badchunks/{n}.bin");
                    std::fs::write(&path, &body[used..]).ok();
                    println!("   DECODE FAILED: {e}  (dumped to {path})");
                }
            }
        }
        if n > 400 {
            println!("(stopping after {n} packets)");
            break;
        }
    }
    let _ = secs;
}
