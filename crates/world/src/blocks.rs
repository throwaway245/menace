//! The global block state registry for 1.20.1.
//!
//! Generated from the *official* data generator output (see
//! `tools/gen_data.py`): `blocks.json` gives us every state id and its
//! properties, the client jar gives us a mean colour per block.
//!
//! 24135 states × 6 bytes — small enough to `include_bytes!` and parse once
//! into a `OnceLock`, which keeps the crate dependency free at runtime.

use std::sync::OnceLock;

const BLOCKS_BIN: &[u8] = include_bytes!("../../../assets/blocks.bin");
const NAMES_BIN: &[u8] = include_bytes!("../../../assets/block_names.bin");
const COLOR_BIN: &[u8] = include_bytes!("../../../assets/block_color.bin");

/// How a block should be drawn.  The renderer maps these onto meshes; the
/// collision code only cares about [`Shape::is_collidable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Shape {
    Air = 0,
    Cube = 1,
    Slab = 2,
    Stairs = 3,
    Cross = 4,
    Liquid = 5,
    Flat = 6,
    Fence = 7,
    Pane = 8,
    Door = 9,
    Trapdoor = 10,
    SmallBox = 11,
    Sign = 12,
    Ladder = 13,
    Rail = 14,
    Invisible = 15,
}

impl Shape {
    pub fn from_u8(v: u8) -> Shape {
        match v {
            1 => Shape::Cube,
            2 => Shape::Slab,
            3 => Shape::Stairs,
            4 => Shape::Cross,
            5 => Shape::Liquid,
            6 => Shape::Flat,
            7 => Shape::Fence,
            8 => Shape::Pane,
            9 => Shape::Door,
            10 => Shape::Trapdoor,
            11 => Shape::SmallBox,
            12 => Shape::Sign,
            13 => Shape::Ladder,
            14 => Shape::Rail,
            15 => Shape::Invisible,
            _ => Shape::Air,
        }
    }
}

pub const F_OPAQUE: u8 = 1 << 0;
pub const F_SOLID: u8 = 1 << 1;
pub const F_CUTOUT: u8 = 1 << 2;
pub const F_WATER: u8 = 1 << 3;
pub const F_FULLBRIGHT: u8 = 1 << 4;

#[derive(Clone, Copy, Debug)]
pub struct BlockState {
    /// Index into [`BlockTable::name`].
    pub name_id: u16,
    pub shape: Shape,
    pub flags: u8,
    /// Packed properties: facing (3 bits), half (1), axis (2), level (4).
    pub props: u16,
}

impl BlockState {
    pub fn is_air(&self) -> bool {
        matches!(self.shape, Shape::Air)
    }
    pub fn is_liquid(&self) -> bool {
        matches!(self.shape, Shape::Liquid)
    }
    pub fn is_water(&self) -> bool {
        self.flags & F_WATER != 0
    }
    /// Blocks that stop movement.
    pub fn is_solid(&self) -> bool {
        self.flags & F_SOLID != 0
    }
    /// Blocks that hide the face of their neighbour.
    pub fn is_opaque(&self) -> bool {
        self.flags & F_OPAQUE != 0
    }
    pub fn is_cutout(&self) -> bool {
        self.flags & F_CUTOUT != 0
    }
    pub fn has_collision(&self) -> bool {
        self.is_solid()
    }
    pub fn facing(&self) -> u8 {
        (self.props & 7) as u8
    }
    pub fn is_top_half(&self) -> bool {
        (self.props >> 3) & 1 == 1
    }
    pub fn axis(&self) -> u8 {
        ((self.props >> 4) & 3) as u8
    }
    /// Snow layers (1-8), water level (0-15), or 0.
    pub fn level(&self) -> u8 {
        ((self.props >> 6) & 0xF) as u8
    }
}

pub struct BlockTable {
    states: Vec<BlockState>,
    names: Vec<String>,
    /// per block name: mean colour of its vanilla texture + tint flag
    colors: Vec<[u8; 4]>,
}

static TABLE: OnceLock<BlockTable> = OnceLock::new();

impl BlockTable {
    /// The process-wide table, parsed on first use (≈1 ms).
    pub fn get() -> &'static BlockTable {
        TABLE.get_or_init(BlockTable::parse)
    }

    fn parse() -> BlockTable {
        assert_eq!(&BLOCKS_BIN[0..4], b"MNB1", "corrupt blocks.bin");
        let count = u32::from_le_bytes([
            BLOCKS_BIN[4],
            BLOCKS_BIN[5],
            BLOCKS_BIN[6],
            BLOCKS_BIN[7],
        ]) as usize;
        let mut states = Vec::with_capacity(count);
        let mut pos = 8;
        for _ in 0..count {
            let name_id = u16::from_le_bytes([BLOCKS_BIN[pos], BLOCKS_BIN[pos + 1]]);
            let shape = Shape::from_u8(BLOCKS_BIN[pos + 2]);
            let flags = BLOCKS_BIN[pos + 3];
            let props = u16::from_le_bytes([BLOCKS_BIN[pos + 4], BLOCKS_BIN[pos + 5]]);
            states.push(BlockState {
                name_id,
                shape,
                flags,
                props,
            });
            pos += 6;
        }

        assert_eq!(&NAMES_BIN[0..4], b"MNN1", "corrupt block_names.bin");
        let name_count = u16::from_le_bytes([NAMES_BIN[4], NAMES_BIN[5]]) as usize;
        let mut names = Vec::with_capacity(name_count);
        let mut p = 6;
        for _ in 0..name_count {
            let len = u16::from_le_bytes([NAMES_BIN[p], NAMES_BIN[p + 1]]) as usize;
            p += 2;
            names.push(String::from_utf8_lossy(&NAMES_BIN[p..p + len]).to_string());
            p += len;
        }

        let mut colors = Vec::with_capacity(name_count);
        for i in 0..name_count {
            let c = &COLOR_BIN[i * 4..i * 4 + 4];
            colors.push([c[0], c[1], c[2], c[3]]);
        }

        BlockTable {
            states,
            names,
            colors,
        }
    }

    pub fn len(&self) -> usize {
        self.states.len()
    }

    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    pub fn state(&self, id: u16) -> &BlockState {
        // Unknown ids (modded servers) degrade to air rather than panicking.
        self.states
            .get(id as usize)
            .unwrap_or(&BlockState {
                name_id: 0,
                shape: Shape::Air,
                flags: 0,
                props: 0,
            })
    }

    pub fn name(&self, state_id: u16) -> &str {
        let st = self.state(state_id);
        self.names
            .get(st.name_id as usize)
            .map(|s| s.as_str())
            .unwrap_or("air")
    }

    /// Mean texture colour as `[r, g, b, tint]`.
    pub fn color(&self, state_id: u16) -> [u8; 4] {
        let st = self.state(state_id);
        self.colors
            .get(st.name_id as usize)
            .copied()
            .unwrap_or([0, 0, 0, 0])
    }

    pub fn color_of_name(&self, name: &str) -> Option<[u8; 4]> {
        let short = name.trim_start_matches("minecraft:");
        let id = self.names.iter().position(|n| n == short)?;
        self.colors.get(id).copied()
    }

    /// Globally unique id of the first state of `name` (useful for `/setblock`
    /// style automation, e.g. `state_id("stone")`).
    pub fn state_id(&self, name: &str) -> Option<u16> {
        let short = name.trim_start_matches("minecraft:");
        let name_id = self.names.iter().position(|n| n == short)? as u16;
        self.states
            .iter()
            .position(|s| s.name_id == name_id)
            .map(|i| i as u16)
    }

    /// Air is always state 0 in vanilla, but derive it to be safe.
    pub fn air(&self) -> u16 {
        self.states
            .iter()
            .position(|s| s.shape == Shape::Air)
            .unwrap_or(0) as u16
    }

    pub fn name_count(&self) -> usize {
        self.names.len()
    }

    pub fn all_names(&self) -> &[String] {
        &self.names
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_loads() {
        let t = BlockTable::get();
        assert!(t.len() > 20000, "expected ~24k states, got {}", t.len());
        assert_eq!(t.name(0), "air");
        assert!(t.state(0).is_air());
    }

    #[test]
    fn well_known_blocks() {
        let t = BlockTable::get();
        let stone = t.state_id("stone").expect("stone");
        assert_eq!(t.name(stone), "stone");
        assert!(t.state(stone).is_solid());
        assert!(t.state(stone).is_opaque());

        let water = t.state_id("water").expect("water");
        assert!(t.state(water).is_liquid());
        assert!(t.state(water).is_water());
        assert!(!t.state(water).is_solid());

        let glass = t.state_id("glass").expect("glass");
        assert!(!t.state(glass).is_opaque(), "glass must not cull neighbours");
        assert!(t.state(glass).is_solid());

        let grass = t.state_id("grass_block").expect("grass_block");
        let c = t.color(grass);
        assert!(c[3] == 1, "grass is biome tinted");
    }

    #[test]
    fn stairs_keep_their_facing() {
        let t = BlockTable::get();
        // find an oak stairs state facing east, bottom half
        for id in 0..t.len() as u16 {
            if t.name(id) == "oak_stairs" && t.state(id).facing() == 5 && !t.state(id).is_top_half() {
                assert_eq!(t.state(id).shape, Shape::Stairs);
                return;
            }
        }
        panic!("no east-facing bottom oak stairs state found");
    }
}
