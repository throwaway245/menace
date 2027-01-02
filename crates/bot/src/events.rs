//! The bot's two channels: [`Command`] in, [`Event`] out.
//!
//! `Command`s are fire-and-forget requests from the UI or from your program;
//! `Event`s are everything interesting that came off the wire.  Both are cheap
//! to clone so many consumers can listen.

use crate::state::{ChatEntry, Input, ItemStack, PlayerInfo, Uuid, Vec3};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hand {
    Main,
    Off,
}

/// A block face.  Matches the protocol's face enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    Bottom = 0,
    Top = 1,
    North = 2,
    South = 3,
    West = 4,
    East = 5,
}

impl Face {
    pub fn from_u8(v: u8) -> Face {
        match v {
            1 => Face::Top,
            2 => Face::North,
            3 => Face::South,
            4 => Face::West,
            5 => Face::East,
            _ => Face::Bottom,
        }
    }

    pub fn opposite(self) -> Face {
        match self {
            Face::Bottom => Face::Top,
            Face::Top => Face::Bottom,
            Face::North => Face::South,
            Face::South => Face::North,
            Face::West => Face::East,
            Face::East => Face::West,
        }
    }

    /// Offset of the neighbouring block across this face.
    pub fn offset(self) -> (i32, i32, i32) {
        match self {
            Face::Bottom => (0, -1, 0),
            Face::Top => (0, 1, 0),
            Face::North => (0, 0, -1),
            Face::South => (0, 0, 1),
            Face::West => (-1, 0, 0),
            Face::East => (1, 0, 0),
        }
    }
}

/// A click order: the bot paths to it and acts when it gets there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Task {
    /// Walk to a block position (feet on the standable cell `x, y, z`).
    MoveTo { x: i32, y: i32, z: i32 },
    /// Walk within reach of a live entity and hit it, repeatedly.
    Attack { entity_id: i32 },
    /// Walk within reach of a block and right-click it (opens chests, levers…).
    Use { x: i32, y: i32, z: i32 },
}

/// How to press a slot in an open container (`Click Container` mode).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickMode {
    /// Left/right click: pick the stack up or put it down (button 0/1).
    Pickup,
    /// Shift-click: quick-move the stack between the container and inventory.
    QuickMove,
    /// Number-key swap: `button` is the hotbar slot (0–8) to swap with.
    Swap,
    /// Middle click (creative): clone the stack.
    Clone,
    /// Drop the stack: button 0 = one item, 1 = the whole stack.
    Throw,
    /// Paint-distribute a cursor stack across slots.
    QuickCraft,
    /// Double click: gather matching items onto the cursor.
    PickupAll,
}

impl ClickMode {
    /// The protocol's mode number.
    pub fn id(self) -> i32 {
        match self {
            ClickMode::Pickup => 0,
            ClickMode::QuickMove => 1,
            ClickMode::Swap => 2,
            ClickMode::Clone => 3,
            ClickMode::Throw => 4,
            ClickMode::QuickCraft => 5,
            ClickMode::PickupAll => 6,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Command {
    /// Start a click order (replaces any previous one).
    Order(Task),
    /// Drop the current order and stop.
    CancelOrder,
    /// Replace the movement input (cleared automatically after `ticks` if set).
    SetInput(Input),
    /// Walk to a horizontal position, jumping over obstacles.
    Goto { x: f64, z: f64, tolerance: f64 },
    CancelGoto,
    Look { yaw: f32, pitch: f32 },
    LookAt { x: f64, y: f64, z: f64 },
    Say(String),
    Perform(String),
    BreakBlock { x: i32, y: i32, z: i32 },
    PlaceBlock { x: i32, y: i32, z: i32, face: Face, cursor: (f32, f32, f32), hand: Hand },
    /// Drop the held stack (or one item of it) like pressing Q.
    DropItem { all: bool },
    UseItem(Hand),
    Attack { entity_id: i32 },
    /// Right-click an entity (trade with a villager, mount a horse, …) without
    /// attacking it.
    UseEntity { entity_id: i32, hand: Hand },
    Swing(Hand),
    Respawn,
    SetSprint(bool),
    SetSneak(bool),
    SetFlying(bool),
    /// Ask the server for a different view distance (2–32 chunks).  The server
    /// is free to clamp or ignore it.
    SetViewDistance(i8),
    Jump,
    /// Creative-mode inventory write: hotbar slots 0..8.
    CreativeSlot { slot: i8, item: String, count: i8 },
    SetHeldSlot(i8),
    /// Press a slot in an open container (`Click Container`).  `button` and
    /// `mode` behave like the vanilla client's click: see [`ClickMode`].
    ClickContainer {
        window_id: u8,
        slot: i16,
        button: i8,
        mode: ClickMode,
    },
    /// Close the container that is open, if any.
    CloseContainer,
    /// Send an arbitrary packet (id + payload) — escape hatch for experiments.
    Raw { id: i32, payload: Vec<u8> },
    Disconnect,
    /// Ask for a fresh [`Event::Snapshot`].
    Ping,
}

#[derive(Clone, Debug)]
pub struct BlockChange {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub state: u16,
}

#[derive(Clone, Debug)]
pub enum Event {
    /// TCP connection established.
    Connected { address: String },
    /// Login accepted; the play state begins with this event.
    Joined {
        username: String,
        entity_id: i32,
        gamemode: u8,
        dimension: String,
        position: Vec3,
    },
    Disconnected { reason: String },
    Chat(ChatEntry),
    PlayerJoined(PlayerInfo),
    PlayerLeft(Uuid),
    HealthChanged { health: f32, food: i32 },
    Died { message: Option<String> },
    Respawned,
    ChunkLoaded { x: i32, z: i32 },
    ChunkUnloaded { x: i32, z: i32 },
    BlockChanged(BlockChange),
    HotbarChanged { slot: i8, item: ItemStack },
    /// A container window opened (`Open Screen`).  The slots fill in with the
    /// next `ContainerUpdated` / `ContainerSlotChanged` events, and stay
    /// readable as [`crate::state::PlayerState::container`].
    ContainerOpened {
        window_id: u8,
        menu_type: i32,
        title: String,
    },
    /// The server sent the full content of an open container.
    ContainerUpdated { window_id: u8 },
    /// One slot of an open container changed.
    ContainerSlotChanged { window_id: u8, slot: i16, item: ItemStack },
    /// A container window closed (we asked, or the server told us to).
    ContainerClosed { window_id: u8 },
    WorldTime { age: i64, time: i64 },
    /// A packet we parsed but do not act on; handy while developing.
    Tick { tick: u64 },
    Snapshot(Box<crate::state::Snapshot>),
    Error(String),
    /// The bot loop has ended (socket closed, kicked, or `Disconnect` sent).
    Closed,
}

impl Event {
    pub fn is_fatal(&self) -> bool {
        matches!(self, Event::Closed | Event::Disconnected { .. })
    }
}
