//! Debug helper: walk the section headers of the first chunk packet.
use menace_protocol::{conn::Connection, serverbound as sb, buf::Reader, ProtocolVersion};

fn main() {
    let mut conn = Connection::connect("127.0.0.1:25565", std::time::Duration::from_secs(10)).unwrap();
    let (id, p) = sb::handshake(ProtocolVersion::V1_20_1.number(), "localhost", 25565, 2);
    conn.write_packet(id, &p).unwrap();
    let (id, p) = sb::login_start("ChunkDump", None);
    conn.write_packet(id, &p).unwrap();
    let mut shown = 0;
    loop {
        let body = conn.read_packet().unwrap();
        let mut r = Reader::new(&body);
        let pid = r.varint().unwrap();
        let data = r.rest();
        match pid {
            0x03 if data.len() < 8 => { conn.set_compression(Reader::new(data).varint().unwrap()); }
            0x24 => {
                let mut r = Reader::new(data);
                let x = r.i32().unwrap();
                let z = r.i32().unwrap();
                // skip heightmaps nbt
                let (_, used) = menace_protocol::chunk::debug_skip_nbt(r.peek()).unwrap();
                r.take(used).unwrap();
                let size = r.varint().unwrap();
                let blob = r.take(size as usize).unwrap();
                println!("chunk ({x},{z}) blob={} bytes", blob.len());
                std::fs::write("/tmp/chunk.bin", blob).unwrap();
                let mut d = Reader::new(blob);
                for i in 0..6 {
                    let start = d.pos();
                    let bc = d.i16().unwrap();
                    let sbits = d.u8().unwrap();
                    let (spal, slongs) = if sbits == 0 { (1, d.varint().unwrap()) } else {
                        let n = if sbits <= 8 { d.varint().unwrap() } else { 0 };
                        for _ in 0..n { d.varint().unwrap(); }
                        let l = d.varint().unwrap();
                        for _ in 0..l { d.u64().unwrap(); }
                        (n, l)
                    };
                    let bbits = d.u8().unwrap();
                    let (bpal, blongs) = if bbits == 0 { (1, d.varint().unwrap()) } else {
                        let n = if bbits <= 8 { d.varint().unwrap() } else { 0 };
                        for _ in 0..n { d.varint().unwrap(); }
                        let l = d.varint().unwrap();
                        for _ in 0..l { d.u64().unwrap(); }
                        (n, l)
                    };
                    println!("  sec{i}: block_count={bc} states(bits={sbits},pal={spal},longs={slongs}) biomes(bits={bbits},pal={bpal},longs={blongs}) consumed={}", d.pos()-start);
                    if d.is_empty() { println!("  (blob exhausted)"); break; }
                }
                shown += 1;
                if shown >= 1 { break; }
            }
            _ => {}
        }
    }
}
