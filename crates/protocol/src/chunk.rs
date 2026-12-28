//! Chunk section decoding.
//!
//! In 1.20.1 a chunk is sent as a flat byte blob.  Every 16³ section holds a
//! "paletted container" of block states: either a single value, a local palette
//! with indices packed into `i64`s, or (for busy sections) direct global ids.
//!
//! The biomes use the same container type with 64 entries (4×4×4 columns).

use std::collections::BTreeMap;

use crate::buf::{err, Reader, Result};

#[derive(Clone, Debug, Default)]
pub struct Section {
    /// Number of non-air blocks, as reported by the server (used to skip work).
    pub block_count: i16,
    /// 4096 global block state ids, in y/z/x order (`(y << 8) | (z << 4) | x`).
    pub states: Vec<u16>,
    /// 64 biome ids, in 4×4×4 order.
    pub biomes: Vec<u8>,
}

impl Section {
    pub fn get(&self, x: usize, y: usize, z: usize) -> u16 {
        self.states[(y << 8) | (z << 4) | x]
    }
}

#[derive(Clone, Debug)]
pub struct BlockEntity {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub kind: String,
    /// Raw NBT bytes (unparsed; block entity data is only needed by mods).
    pub data: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct ChunkData {
    pub x: i32,
    pub z: i32,
    /// Bottom section first.
    pub sections: Vec<Section>,
    pub block_entities: Vec<BlockEntity>,
    pub heightmaps: BTreeMap<String, Vec<i64>>,
    /// Sky light arrays per section, 2048 nibbles each (may be empty).
    pub sky_light: Vec<[u8; 2048]>,
    pub block_light: Vec<[u8; 2048]>,
}

/// Decode the body of `Chunk Data and Update Light` (0x24).
pub fn decode_chunk_packet(r: &mut Reader, section_count: usize) -> Result<ChunkData> {
    let x = r.i32()?;
    let z = r.i32()?;

    // Heightmaps: a full NBT compound (named or unnamed depending on server).
    let heightmaps = decode_heightmaps(r)?;

    let size = r.varint()?;
    if size < 0 || size as usize > 16 * 1024 * 1024 {
        return err(format!("implausible chunk data size {size}"));
    }
    let data = r.take(size as usize)?;
    let mut d = Reader::new(data);

    let mut sections = Vec::with_capacity(section_count);
    for _ in 0..section_count {
        let block_count = d.i16()?;
        let states_raw = read_paletted(&mut d, 4096)?;
        let biomes_raw = read_paletted(&mut d, 64)?;
        let mut states = vec![0u16; 4096];
        for (i, v) in states_raw.iter().take(4096).enumerate() {
            // Vanilla state ids fit in 16 bits (24135 states in 1.20.1); we clamp
            // anything larger so a modded server cannot panic us.
            states[i] = u16::try_from(*v).unwrap_or(0);
        }
        let mut biomes = vec![0u8; 64];
        for (i, v) in biomes_raw.iter().take(64).enumerate() {
            // Vanilla biome registry ids fit in u8, but a modded server may
            // not: clamp instead of truncating.
            biomes[i] = (*v).min(u8::MAX as u32) as u8;
        }
        sections.push(Section {
            block_count,
            states,
            biomes,
        });
    }

    // ---- block entities -------------------------------------------------
    //
    // These are *not* needed to walk around or to render the world, and the
    // payloads are the most fragile part of the packet (modded/unknown NBT
    // tags, spawner data, ...).  A single unparsable block entity used to make
    // the whole chunk unusable, which is fatal for a client: the chunk under
    // the player never arrives, so it refuses to move.  Parse them on a
    // best-effort basis instead and stop at the first entry we do not
    // understand, leaving the rest of the packet alone.
    let mut block_entities = Vec::new();
    if let Ok(n) = r.varint() {
        for _ in 0..n.clamp(0, 1024) {
            let mark = r.pos();
            let parsed = (|| -> Result<()> {
                let packed_xz = r.u8()?;
                let y = r.u16()? as i16;
                let kind = r.varint()?;
                let (_, used) = decode_nbt_any(r)?;
                let raw = r.peek()[..used].to_vec();
                let bx = (packed_xz >> 4) as i32 & 0xF;
                let bz = (packed_xz & 0xF) as i32;
                block_entities.push(BlockEntity {
                    x: (x << 4) + bx,
                    y: y as i32,
                    z: (z << 4) + bz,
                    kind: format!("id:{kind}"),
                    data: raw,
                });
                r.take(used).map(|_| ())
            })();
            if parsed.is_err() {
                r.seek(mark);
                break;
            }
        }
    }

    // ---- light ----------------------------------------------------------
    //
    // Light is deliberately not decoded: the renderer bakes its own per-face
    // shading and the physics never looks at it, while the layout is the part
    // of this packet that varies most between versions.  Skipping the rest of
    // the packet is always safe because the packet is length framed.
    Ok(ChunkData {
        x,
        z,
        sections,
        block_entities,
        heightmaps,
        sky_light: Vec::new(),
        block_light: Vec::new(),
    })
}

fn decode_heightmaps(r: &mut Reader) -> Result<BTreeMap<String, Vec<i64>>> {
    let mut out = BTreeMap::new();
    let (tag, used) = decode_nbt_any(r)?;
    collect_long_arrays(&tag, &mut out);
    let _ = r.take(used)?;
    Ok(out)
}

/// NBT on the wire may be the "named" form (with an empty root name, which is
/// what vanilla's `FriendlyByteBuf` writes) or the unnamed form.  Sniff it.
pub fn decode_nbt_any(r: &Reader) -> Result<(menace_nbt::Tag, usize)> {
    let peek = r.peek();
    if peek.is_empty() {
        return err("missing nbt payload");
    }
    let looks_named_empty = peek.len() >= 3 && peek[1] == 0 && peek[2] == 0;
    if looks_named_empty {
        let (_, tag, used) = menace_nbt::decode_named(peek)?;
        return Ok((tag, used));
    }
    match menace_nbt::decode_unnamed(peek) {
        Ok((tag, used)) => Ok((tag, used)),
        Err(e) => {
            let named = menace_nbt::decode_named(peek);
            match named {
                Ok((_, tag, used)) => Ok((tag, used)),
                Err(e2) => err(format!(
                    "unreadable nbt: {e} / named: {e2} (head {:02x?}, {} bytes)",
                    &peek[..peek.len().min(16)],
                    peek.len()
                )),
            }
        }
    }
}

fn collect_long_arrays(tag: &menace_nbt::Tag, out: &mut BTreeMap<String, Vec<i64>>) {
    if let Some(map) = tag.as_compound() {
        for (k, v) in map {
            if let menace_nbt::Tag::LongArray(arr) = v {
                out.insert(k.clone(), arr.clone());
            }
        }
    }
}

#[allow(dead_code)]
fn read_bitset(r: &mut Reader) -> Result<Vec<u64>> {
    let n = r.varint()?;
    if n < 0 || n > 32 {
        return err(format!("implausible bitset length {n}"));
    }
    let mut out = Vec::with_capacity(n as usize);
    for _ in 0..n {
        out.push(r.u64()?);
    }
    Ok(out)
}

/// Read a paletted container with `len` entries (4096 for blocks, 64 for biomes).
fn read_paletted(r: &mut Reader, len: usize) -> Result<Vec<u32>> {
    let bits = r.u8()?;
    if bits == 0 {
        // Single valued palette: the value, then a data array length which is
        // always present (and always zero) even though there is no data.
        let value = r.varint()?;
        let _data_len = r.varint()?;
        return Ok(vec![value as u32; len]);
    }
    if bits > 32 {
        return err(format!("implausible bits per entry {bits}"));
    }
    let mut palette = Vec::new();
    if bits <= 8 {
        let n = r.varint()?;
        if n < 0 || n > 65536 {
            return err(format!("implausible palette length {n}"));
        }
        palette.reserve(n as usize);
        for _ in 0..n {
            palette.push(r.varint()? as u32);
        }
    }
    let long_count = r.varint()?;
    if long_count < 0 {
        return err("negative data array length");
    }
    let longs = long_count as usize;
    let entries_per_long = 64 / bits as usize;
    let mask = (1u64 << bits) - 1;
    let mut out = Vec::with_capacity(len);
    let mut idx = 0usize;
    for l in 0..longs {
        let word = r.u64()?;
        if idx >= len {
            break;
        }
        for k in 0..entries_per_long {
            if idx >= len {
                break;
            }
            let value = ((word >> (k * bits as usize)) & mask) as u32;
            out.push(if bits <= 8 {
                *palette.get(value as usize).unwrap_or(&0)
            } else {
                value
            });
            idx += 1;
            let _ = l;
        }
    }
    out.resize(len, 0);
    Ok(out)
}

/// `Update Section Blocks` (0x43): a batch of individually changed blocks.
pub fn decode_section_blocks(r: &mut Reader) -> Result<(i64, Vec<(i32, i32, i32, u16)>)> {
    let section = r.i64()?;
    let n = r.varint()?;
    if n < 0 || n > 65536 {
        return err(format!("implausible block update count {n}"));
    }
    let base_x = ((section >> 42) as i32) << 4;
    let base_y = (((section << 44) >> 44) as i32) << 4;
    let base_z = (((section << 22) >> 42) as i32) << 4;
    let mut out = Vec::with_capacity(n as usize);
    for _ in 0..n {
        // vanilla: one VarLong per change, `(block state id << 12) | position`,
        // where the 12-bit position is `(x << 8) | (z << 4) | y`, section-relative.
        let entry = r.varlong()?;
        let state = (entry >> 12) as u16;
        let pos = (entry & 0xFFF) as i32;
        let bx = (pos >> 8) & 0xF;
        let bz = (pos >> 4) & 0xF;
        let by = pos & 0xF;
        out.push((base_x + bx, base_y + by, base_z + bz, state));
    }
    Ok((section, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buf::Writer;

    /// A single-valued paletted container: `bits = 0`, the value, and the data
    /// array length (always present, always zero — vanilla writes the field even
    /// though there is no data, and the server's own output relies on it).
    fn paletted_single(value: i32) -> Vec<u8> {
        let mut w = Writer::new();
        w.u8(0).varint(value).varint(0);
        w.into_inner()
    }

    #[test]
    fn single_valued_palette() {
        let bytes = paletted_single(42);
        let mut r = Reader::new(&bytes);
        let out = read_paletted(&mut r, 8).unwrap();
        assert_eq!(out, vec![42u32; 8]);
    }

    #[test]
    fn packed_palette_of_four() {
        // bits=4 -> 16 entries per long, palette of 3 values
        let mut w = Writer::new();
        w.u8(4).varint(3).varint(10).varint(20).varint(30);
        // 8 entries: 0,1,2,0,1,2,0,1
        let mut word: u64 = 0;
        for (i, v) in [0u64, 1, 2, 0, 1, 2, 0, 1].iter().enumerate() {
            word |= v << (i * 4);
        }
        w.varint(1).u64(word);
        let bytes = w.into_inner();
        let mut r = Reader::new(&bytes);
        let out = read_paletted(&mut r, 8).unwrap();
        assert_eq!(out, vec![10, 20, 30, 10, 20, 30, 10, 20]);
    }
}

/// Debug helper: measure an NBT blob without consuming it.
pub fn debug_skip_nbt(buf: &[u8]) -> Result<(menace_nbt::Tag, usize)> {
    let r = Reader::new(buf);
    decode_nbt_any(&r)
}

#[cfg(test)]
mod section_tests {
    use super::*;
    use crate::buf::Writer;

    #[test]
    fn section_block_updates_use_vanilla_layout() {
        // section (4, 3, -2); one change at section-relative (5, 7, 9) to state 42
        let section: i64 = ((4i64 & 0x3F_FFFF) << 42) | (3i64 & 0xF_FFFF) | ((-2i64 & 0x3F_FFFF) << 20);
        let mut w = Writer::new();
        w.i64(section).varint(1).varlong((42i64 << 12) | ((5 << 8) | (9 << 4) | 7));
        let bytes = w.into_inner();
        let mut r = Reader::new(&bytes);
        let (sec, updates) = decode_section_blocks(&mut r).unwrap();
        assert_eq!(sec, section);
        assert_eq!(updates, vec![(69, 55, -23, 42)]);
    }
}
