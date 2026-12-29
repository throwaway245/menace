//! `menace-world` — the client's copy of the world.
//!
//! * [`blocks`] — the global block state table (generated from official data)
//! * [`Chunk`]/[`Section`] — bit-packed 16³ sections, ~2 KB each instead of 8 KB
//! * [`World`] — chunk map, block access, collision boxes, raycasting
//!
//! Everything here is plain `std`; the structs are `Send + Sync` so the network
//! thread, the bot tick loop and the browser gateway can share one world behind
//! an `RwLock`.
#![forbid(unsafe_code)]


pub mod blocks;
pub mod registries;

pub use blocks::{BlockState, BlockTable, Shape};
pub use registries::Registries;

use std::collections::HashMap;

use menace_protocol::chunk::ChunkData;

/// A 16³ section of blocks, palette compressed.
#[derive(Clone, Debug, Default)]
pub struct Section {
    bits: u8,
    palette: Vec<u16>,
    data: Vec<u64>,
    /// number of non-air blocks (0 → never rendered)
    pub non_air: u16,
}

const SECTION_VOLUME: usize = 4096;

impl Section {
    pub fn from_blocks(blocks: &[u16]) -> Section {
        // Unique states, in first-seen order.  A section can hold up to 4096
        // distinct states (16x16x16), so this is deliberately unbounded: the
        // wire format allows palettes of up to 16 bits, and a section full of
        // distinct blocks must not silently collapse onto one state.
        let mut palette: Vec<u16> = Vec::new();
        for &b in blocks.iter().take(SECTION_VOLUME) {
            if !palette.contains(&b) {
                palette.push(b);
            }
        }
        let air = BlockTable::get().air();
        let non_air = blocks.iter().filter(|&&b| b != air).count() as u16;

        if palette.len() <= 1 {
            let value = palette.first().copied().unwrap_or(air);
            return Section {
                bits: 0,
                palette: vec![value],
                data: Vec::new(),
                non_air,
            };
        }

        // 4 bits is the vanilla minimum, and it keeps the packing simple.
        let bits = {
            let mut b = 4u8;
            while (1usize << b) < palette.len() {
                b += 1;
            }
            b.min(16)
        };
        let per_long = 64 / bits as usize;
        let longs = SECTION_VOLUME.div_ceil(per_long);
        let mut data = vec![0u64; longs];
        // Palette lookups must be O(1) — the inner loop runs 4096 times per
        // section.  A state either has a palette entry or it does not, and the
        // palette itself is built from these blocks, so absence is impossible.
        let mut pos_of_state = std::collections::HashMap::new();
        for (i, &s) in palette.iter().enumerate() {
            pos_of_state.insert(s, i as u64);
        }
        for (i, &b) in blocks.iter().take(SECTION_VOLUME).enumerate() {
            let index = pos_of_state[&b];
            let word = i / per_long;
            let shift = (i % per_long) * bits as usize;
            data[word] |= index << shift;
        }
        Section {
            bits,
            palette,
            data,
            non_air,
        }
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize, z: usize) -> u16 {
        self.get_index((y << 8) | (z << 4) | x)
    }

    #[inline]
    pub fn get_index(&self, index: usize) -> u16 {
        if self.bits == 0 {
            return self.palette.first().copied().unwrap_or(0);
        }
        let per_long = 64 / self.bits as usize;
        let word = self.data[index / per_long];
        let shift = (index % per_long) * self.bits as usize;
        let mask = (1u64 << self.bits) - 1;
        let idx = ((word >> shift) & mask) as usize;
        self.palette.get(idx).copied().unwrap_or(0)
    }

    /// This section's palette indices re-packed into u32 words (no
    /// straddling) for the gateway's wire format, together with the packing
    /// width to announce (0 when uniform, else this section's own 4..=16).
    /// The browser decodes straight from these bits, so no per-cell palette
    /// round-trip is needed on the way out.
    pub fn pack_words_u32(&self) -> (u8, Vec<u32>) {
        if self.bits == 0 {
            return (0, Vec::new());
        }
        let bits = self.bits as usize;
        let per_word = 32 / bits;
        let per_long = 64 / bits;
        let words = SECTION_VOLUME.div_ceil(per_word);
        let mut out = vec![0u32; words];
        let mask = (1u64 << bits) - 1;
        for index in 0..SECTION_VOLUME {
            let long = self.data[index / per_long];
            let value = ((long >> ((index % per_long) * bits)) & mask) as u32;
            out[index / per_word] |= value << ((index % per_word) * bits);
        }
        (self.bits, out)
    }

    /// Mutable access: writes the value through, keeping the palette and the
    /// non-air count consistent.
    pub fn set(&mut self, x: usize, y: usize, z: usize, value: u16) {
        let index = (y << 8) | (z << 4) | x;
        let old = self.get_index(index);
        if old == value {
            return;
        }

        if self.bits == 0 {
            // Expand the uniform section into a real palette.
            let mut blocks = vec![old; SECTION_VOLUME];
            blocks[index] = value;
            *self = Section::from_blocks(&blocks);
            return;
        }

        let pos = match self.palette.iter().position(|&p| p == value) {
            Some(p) => p,
            None => {
                if (self.palette.len() as u64) < (1u64 << self.bits) {
                    self.palette.push(value);
                    self.palette.len() - 1
                } else {
                    // out of palette space: rebuild with one more bit
                    let mut blocks = vec![0u16; SECTION_VOLUME];
                    for i in 0..SECTION_VOLUME {
                        blocks[i] = self.get_index(i);
                    }
                    blocks[index] = value;
                    *self = Section::from_blocks(&blocks);
                    return;
                }
            }
        };
        let per_long = 64 / self.bits as usize;
        let word = index / per_long;
        let shift = (index % per_long) * self.bits as usize;
        let mask = ((1u64 << self.bits) - 1) << shift;
        self.data[word] = (self.data[word] & !mask) | ((pos as u64) << shift);

        // Keep the non-air count truthful now that we know old and new.
        let air = BlockTable::get().air();
        if old != air && value == air {
            self.non_air = self.non_air.saturating_sub(1);
        } else if old == air && value != air {
            self.non_air = self.non_air.saturating_add(1);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.non_air == 0
    }

    pub fn palette(&self) -> &[u16] {
        &self.palette
    }
}

#[derive(Clone, Debug)]
pub struct Chunk {
    pub x: i32,
    pub z: i32,
    /// index 0 is the bottom-most section of the dimension
    pub sections: Vec<Section>,
    pub block_entities: Vec<menace_protocol::chunk::BlockEntity>,
}

impl Chunk {
    pub fn from_data(data: &ChunkData) -> Chunk {
        let sections = data
            .sections
            .iter()
            .map(|s| Section::from_blocks(&s.states))
            .collect();
        Chunk {
            x: data.x,
            z: data.z,
            sections,
            block_entities: data.block_entities.clone(),
        }
    }
}

/// A raycast hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub state: u16,
    /// face index: 0=bottom, 1=top, 2=north, 3=south, 4=west, 5=east
    pub face: u8,
    pub distance: f32,
}

#[derive(Clone, Debug)]
pub struct World {
    pub chunks: HashMap<(i32, i32), Chunk>,
    pub min_y: i32,
    pub height: i32,
    pub name: String,
}

impl Default for World {
    fn default() -> Self {
        World::new(-64, 384)
    }
}

impl World {
    pub fn new(min_y: i32, height: i32) -> World {
        World {
            chunks: HashMap::new(),
            min_y,
            height,
            name: "minecraft:overworld".into(),
        }
    }

    pub fn section_count(&self) -> usize {
        (self.height / 16).max(0) as usize
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Create an empty chunk if it does not exist yet (used by tests and by the
    /// creative-mode world editor in the browser).
    pub fn ensure_chunk(&mut self, x: i32, z: i32) -> &mut Chunk {
        let sections = self.section_count();
        let air = BlockTable::get().air();
        self.chunks.entry((x, z)).or_insert_with(|| Chunk {
            x,
            z,
            sections: (0..sections)
                .map(|_| Section::from_blocks(&vec![air; SECTION_VOLUME]))
                .collect(),
            block_entities: Vec::new(),
        })
    }

    pub fn insert_chunk(&mut self, data: &ChunkData) {
        let chunk = Chunk::from_data(data);
        self.chunks.insert((chunk.x, chunk.z), chunk);
    }

    /// True if the chunk containing block column (x, z) has been received.
    pub fn has_chunk_at(&self, x: i32, z: i32) -> bool {
        self.chunks.contains_key(&(x >> 4, z >> 4))
    }

    pub fn unload_chunk(&mut self, x: i32, z: i32) {
        self.chunks.remove(&(x, z));
    }

    pub fn clear(&mut self) {
        self.chunks.clear();
    }

    /// Global block state id at a world position (air outside loaded chunks).
    pub fn get_block(&self, x: i32, y: i32, z: i32) -> u16 {
        let air = BlockTable::get().air();
        if y < self.min_y || y >= self.min_y + self.height {
            return air;
        }
        let chunk = match self.chunks.get(&(x >> 4, z >> 4)) {
            Some(c) => c,
            None => return air,
        };
        let sy = ((y - self.min_y) / 16) as usize;
        let section = match chunk.sections.get(sy) {
            Some(s) => s,
            None => return air,
        };
        section.get(
            (x & 0xF) as usize,
            ((y - self.min_y) % 16) as usize,
            (z & 0xF) as usize,
        )
    }

    pub fn set_block(&mut self, x: i32, y: i32, z: i32, state: u16) {
        if y < self.min_y || y >= self.min_y + self.height {
            return;
        }
        let sy = ((y - self.min_y) / 16) as usize;
        if let Some(chunk) = self.chunks.get_mut(&(x >> 4, z >> 4)) {
            if let Some(section) = chunk.sections.get_mut(sy) {
                section.set(
                    (x & 0xF) as usize,
                    ((y - self.min_y) % 16) as usize,
                    (z & 0xF) as usize,
                    state,
                );
            }
        }
    }

    pub fn state(&self, x: i32, y: i32, z: i32) -> &'static BlockState {
        BlockTable::get().state(self.get_block(x, y, z))
    }

    pub fn is_solid(&self, x: i32, y: i32, z: i32) -> bool {
        self.state(x, y, z).has_collision()
    }

    pub fn is_air(&self, x: i32, y: i32, z: i32) -> bool {
        self.state(x, y, z).is_air()
    }

    pub fn is_water(&self, x: i32, y: i32, z: i32) -> bool {
        self.state(x, y, z).is_water()
    }

    /// Highest non-air block in a column, or `None` if the chunk is not loaded.
    pub fn highest_block(&self, x: i32, z: i32) -> Option<i32> {
        let chunk = self.chunks.get(&(x >> 4, z >> 4))?;
        for (i, section) in chunk.sections.iter().enumerate().rev() {
            if section.is_empty() {
                continue;
            }
            for y in (0..16).rev() {
                if !BlockTable::get().state(section.get((x & 0xF) as usize, y, (z & 0xF) as usize)).is_air() {
                    return Some(self.min_y + (i * 16 + y) as i32);
                }
            }
        }
        Some(self.min_y)
    }

    /// Axis aligned collision boxes for a block, in world space.
    /// Returns `None` for blocks without collision.
    pub fn collision_boxes(&self, x: i32, y: i32, z: i32) -> Option<Vec<[f32; 6]>> {
        let state = self.state(x, y, z);
        if !state.has_collision() {
            return None;
        }
        let (fx, fy, fz) = (x as f32, y as f32, z as f32);
        let boxes: Vec<[f32; 6]> = match state.shape {
            Shape::Cube => vec![[fx, fy, fz, fx + 1.0, fy + 1.0, fz + 1.0]],
            Shape::Slab => {
                if state.is_top_half() {
                    vec![[fx, fy + 0.5, fz, fx + 1.0, fy + 1.0, fz + 1.0]]
                } else {
                    vec![[fx, fy, fz, fx + 1.0, fy + 0.5, fz + 1.0]]
                }
            }
            Shape::Stairs => {
                // approximated as a slab plus a quarter block
                let top = state.is_top_half();
                let mut out = Vec::new();
                if top {
                    out.push([fx, fy + 0.5, fz, fx + 1.0, fy + 1.0, fz + 1.0]);
                } else {
                    out.push([fx, fy, fz, fx + 1.0, fy + 0.5, fz + 1.0]);
                }
                out
            }
            Shape::Flat => {
                let height = if state.level() > 0 {
                    (state.level() as f32 / 8.0).clamp(0.125, 1.0)
                } else {
                    1.0
                };
                vec![[fx, fy, fz, fx + 1.0, fy + height, fz + 1.0]]
            }
            Shape::Fence | Shape::Pane | Shape::Trapdoor | Shape::SmallBox => {
                vec![[
                    fx + 0.375,
                    fy,
                    fz + 0.375,
                    fx + 0.625,
                    fy + 1.0,
                    fz + 0.625,
                ]]
            }
            Shape::Door => vec![[fx, fy, fz, fx + 1.0, fy + 1.0, fz + 1.0]],
            _ => vec![[fx, fy, fz, fx + 1.0, fy + 1.0, fz + 1.0]],
        };
        Some(boxes)
    }

    /// DDA voxel traversal (Amanatides & Woo).  Used for block picking.
    pub fn raycast(
        &self,
        origin: (f64, f64, f64),
        direction: (f64, f64, f64),
        max_distance: f64,
    ) -> Option<RayHit> {
        let len = (direction.0 * direction.0 + direction.1 * direction.1 + direction.2 * direction.2)
            .sqrt();
        if len < 1e-9 {
            return None;
        }
        let dir = (direction.0 / len, direction.1 / len, direction.2 / len);
        let mut x = origin.0.floor() as i32;
        let mut y = origin.1.floor() as i32;
        let mut z = origin.2.floor() as i32;

        let step_x = if dir.0 > 0.0 { 1 } else { -1 };
        let step_y = if dir.1 > 0.0 { 1 } else { -1 };
        let step_z = if dir.2 > 0.0 { 1 } else { -1 };

        let inv = |d: f64| if d.abs() < 1e-9 { f64::INFINITY } else { 1.0 / d.abs() };

        let mut t_max_x = if dir.0 == 0.0 {
            f64::INFINITY
        } else {
            (((if dir.0 > 0.0 { x + 1 } else { x }) as f64) - origin.0) * inv(dir.0)
        };
        let mut t_max_y = if dir.1 == 0.0 {
            f64::INFINITY
        } else {
            (((if dir.1 > 0.0 { y + 1 } else { y }) as f64) - origin.1) * inv(dir.1)
        };
        let mut t_max_z = if dir.2 == 0.0 {
            f64::INFINITY
        } else {
            (((if dir.2 > 0.0 { z + 1 } else { z }) as f64) - origin.2) * inv(dir.2)
        };
        let t_delta_x = inv(dir.0);
        let t_delta_y = inv(dir.1);
        let t_delta_z = inv(dir.2);

        let mut face = 0u8;
        let mut t = 0.0f64;
        while t <= max_distance {
            let state = self.get_block(x, y, z);
            if !BlockTable::get().state(state).is_air() {
                return Some(RayHit {
                    x,
                    y,
                    z,
                    state,
                    face,
                    distance: t as f32,
                });
            }
            if t_max_x < t_max_y && t_max_x < t_max_z {
                x += step_x;
                t = t_max_x;
                t_max_x += t_delta_x;
                face = if step_x > 0 { 4 } else { 5 };
            } else if t_max_y < t_max_z {
                y += step_y;
                t = t_max_y;
                t_max_y += t_delta_y;
                face = if step_y > 0 { 0 } else { 1 };
            } else {
                z += step_z;
                t = t_max_z;
                t_max_z += t_delta_z;
                face = if step_z > 0 { 2 } else { 3 };
            }
        }
        None
    }

    /// Does the given box intersect any solid block?
    pub fn box_collides(&self, min: (f64, f64, f64), max: (f64, f64, f64)) -> bool {
        let x0 = min.0.floor() as i32;
        let x1 = (max.0 - 1e-7).floor() as i32;
        let y0 = min.1.floor() as i32;
        let y1 = (max.1 - 1e-7).floor() as i32;
        let z0 = min.2.floor() as i32;
        let z1 = (max.2 - 1e-7).floor() as i32;
        for bx in x0..=x1 {
            for by in y0..=y1 {
                for bz in z0..=z1 {
                    if let Some(boxes) = self.collision_boxes(bx, by, bz) {
                        for b in boxes {
                            if b[0] < max.0 as f32
                                && b[3] > min.0 as f32
                                && b[1] < max.1 as f32
                                && b[4] > min.1 as f32
                                && b[2] < max.2 as f32
                                && b[5] > min.2 as f32
                            {
                                return true;
                            }
                        }
                    }
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use menace_protocol::chunk::{ChunkData, Section as ProtoSection};
    use std::collections::BTreeMap;

    fn flat_chunk(x: i32, z: i32, floor_state: u16) -> ChunkData {
        let air = BlockTable::get().air();
        let mut sections = Vec::new();
        for i in 0..24 {
            let mut states = vec![air; 4096];
            if i == 4 {
                // y = -64 + 64 .. 79
                states = vec![floor_state; 4096];
            }
            sections.push(ProtoSection {
                block_count: if i == 4 { 4096 } else { 0 },
                states,
                biomes: vec![1; 64],
            });
        }
        ChunkData {
            x,
            z,
            sections,
            block_entities: Vec::new(),
            heightmaps: BTreeMap::new(),
            sky_light: Vec::new(),
            block_light: Vec::new(),
        }
    }

    #[test]
    fn section_packing_roundtrip() {
        let stone = BlockTable::get().state_id("stone").unwrap();
        let air = BlockTable::get().air();
        let mut blocks = vec![air; 4096];
        for i in (0..4096).step_by(7) {
            blocks[i] = stone;
        }
        let section = Section::from_blocks(&blocks);
        for i in 0..4096 {
            assert_eq!(
                section.get_index(i),
                blocks[i],
                "mismatch at index {i}"
            );
        }
        assert_eq!(section.non_air as usize, blocks.iter().filter(|&&b| b != air).count());
        // compression actually saves memory
        assert!(section.data.len() * 8 < 4096 * 2);
    }

    #[test]
    fn world_block_access() {
        let stone = BlockTable::get().state_id("stone").unwrap();
        let mut world = World::new(-64, 384);
        world.insert_chunk(&flat_chunk(0, 0, stone));
        // section 4 covers y = 0..15 for min_y = -64
        assert_eq!(world.get_block(3, 5, 7), stone);
        assert!(world.is_solid(3, 5, 7));
        assert!(world.get_block(3, 20, 7) == BlockTable::get().air());
        assert_eq!(world.highest_block(3, 7), Some(15));
        world.set_block(3, 20, 7, stone);
        assert!(world.is_solid(3, 20, 7));
    }

    #[test]
    fn raycast_hits_the_floor() {
        let stone = BlockTable::get().state_id("stone").unwrap();
        let mut world = World::new(-64, 384);
        world.insert_chunk(&flat_chunk(0, 0, stone));
        let hit = world.raycast((8.0, 20.0, 8.0), (0.0, -1.0, 0.0), 10.0).unwrap();
        assert_eq!((hit.x, hit.y, hit.z), (8, 15, 8));
        assert_eq!(hit.face, 1, "hit the top face");
    }

    #[test]
    fn collision_detection() {
        let stone = BlockTable::get().state_id("stone").unwrap();
        let mut world = World::new(-64, 384);
        world.insert_chunk(&flat_chunk(0, 0, stone));
        assert!(world.box_collides((1.0, 15.0, 1.0), (2.0, 16.8, 2.0)));
        assert!(!world.box_collides((1.0, 16.0, 1.0), (2.0, 17.8, 2.0)));
    }

    #[test]
    fn palette_handles_many_states_without_collapsing() {
        // A section holding more distinct states than the old 128-entry cap
        // must round-trip every one of them, not collapse onto palette[0].
        let table = BlockTable::get();
        let state_count = table.len().min(512);
        let mut blocks = vec![0u16; SECTION_VOLUME];
        for i in 0..SECTION_VOLUME {
            blocks[i] = (i % state_count) as u16;
        }
        let section = Section::from_blocks(&blocks);
        for i in 0..SECTION_VOLUME {
            assert_eq!(section.get_index(i), (i % state_count) as u16, "block {i}");
        }
    }

    #[test]
    fn set_tracks_the_non_air_count() {
        let air = BlockTable::get().air();
        let stone = BlockTable::get().state_id("stone").unwrap();
        let wood = BlockTable::get().state_id("oak_planks").unwrap_or(stone);
        let mut section = Section::from_blocks(&vec![air; SECTION_VOLUME]);
        assert_eq!(section.non_air, 0);
        assert!(section.is_empty());

        // air -> stone: one non-air block, section no longer empty
        section.set(0, 0, 0, stone);
        assert_eq!(section.non_air, 1);
        assert!(!section.is_empty());
        assert_eq!(section.get(0, 0, 0), stone);

        // stone -> wood: still one non-air block
        section.set(0, 0, 0, wood);
        assert_eq!(section.non_air, 1);
        assert_eq!(section.get(0, 0, 0), wood);

        // wood -> air: back to empty
        section.set(0, 0, 0, air);
        assert_eq!(section.non_air, 0);
        assert!(section.is_empty());
        assert_eq!(section.get(0, 0, 0), air);
    }

    #[test]
    fn set_expands_the_palette_past_one_entry() {
        let air = BlockTable::get().air();
        let stone = BlockTable::get().state_id("stone").unwrap();
        let dirt = BlockTable::get().state_id("dirt").unwrap_or(stone);
        // A uniform air section becomes a real palette on the first write.
        let mut section = Section::from_blocks(&vec![air; SECTION_VOLUME]);
        section.set(1, 1, 1, stone);
        section.set(2, 2, 2, dirt);
        assert_eq!(section.get(1, 1, 1), stone);
        assert_eq!(section.get(2, 2, 2), dirt);
        assert_eq!(section.non_air, 2);
    }
}
