//! Debug helper: decode /tmp/chunk.bin with the real decoder and report
//! per-section details plus any byte-level desync.
use menace_protocol::{buf::Reader, chunk::decode_chunk_packet};

fn main() {
    let raw = std::fs::read("/tmp/chunk.bin").unwrap();
    let mut w = menace_protocol::Writer::new();
    w.u8(0).varint(0x24);
    // rebuild the packet body: chunk x, z, heightmaps(nbt), size, data
    let blob = &raw;
    // The saved blob excludes the header, so decode it manually the same way
    // decode_chunk_packet does.
    let mut d = Reader::new(blob);
    let mut nonempty = 0;
    for i in 0..24 {
        let bc = d.i16().unwrap();
        let sbits = d.u8().unwrap();
        let mut pal = Vec::new();
        if sbits > 0 && sbits <= 8 {
            let n = d.varint().unwrap();
            for _ in 0..n { pal.push(d.varint().unwrap()); }
        }
        let longs = if sbits == 0 { 0 } else { d.varint().unwrap() };
        for _ in 0..longs { d.u64().unwrap(); }
        let bbits = d.u8().unwrap();
        let mut bpal = Vec::new();
        if bbits == 0 {
            bpal.push(d.varint().unwrap());
        } else if bbits <= 8 {
            let n = d.varint().unwrap();
            for _ in 0..n { bpal.push(d.varint().unwrap()); }
            let l = d.varint().unwrap();
            for _ in 0..l { d.u64().unwrap(); }
        } else {
            let l = d.varint().unwrap();
            for _ in 0..l { d.u64().unwrap(); }
        }
        if bc != 0 || sbits != 0 {
            println!("sec{i}: bc={bc} bits={sbits} pal={pal:?} longs={longs} biomes(bits={bbits},pal={bpal:?})");
            nonempty += 1;
        }
    }
    println!("consumed {} of {} bytes; nonempty sections {nonempty}", d.pos(), blob.len());

    // now the real decoder over a synthesised full packet: reuse the saved blob
    let mut body = menace_protocol::Writer::new();
    body.i32(-9).i32(-5);
    body.u8(0x0a).u16(0).u8(0); // empty compound -> heightmaps
    body.varint(blob.len() as i32).bytes(blob);
    body.varint(0); // no block entities
    body.bool(true); // trust edges
    for _ in 0..4 { body.varint(0); } // 4 empty bitsets
    body.varint(0).varint(0); // no light arrays
    let body = body.into_inner();
    let mut r = Reader::new(&body);
    match decode_chunk_packet(&mut r, 24) {
        Ok(c) => {
            println!("decoded {} sections", c.sections.len());
            for (i, s) in c.sections.iter().enumerate() {
                if s.block_count != 0 {
                    println!("  sec{i}: block_count={} first={}", s.block_count, s.states[0]);
                }
            }
            println!("remaining bytes after decode: {}", r.remaining());
        }
        Err(e) => println!("decode error: {e}"),
    }
}
