//! `menace-bot` — a programmable Minecraft Java Edition client.
//!
//! ```no_run
//! use menace_bot::{Bot, BotConfig};
//! use std::time::Duration;
//!
//! let bot = Bot::connect(BotConfig {
//!     address: "localhost:25565".into(),
//!     username: "Walker".into(),
//!     ..Default::default()
//! })?;
//!
//! bot.say("hello from Rust");
//! bot.goto(20.0, 20.0);        // walk there, jumping over obstacles
//! while let Some(event) = bot.next_event_timeout(Duration::from_secs(1)) {
//!     println!("{event:?}");
//!     if bot.state().position.horizontal_distance_to(menace_bot::Vec3::new(20.0, 0.0, 20.0)) < 1.0 {
//!         break;
//!     }
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! The same object drives the browser client: the gateway reads
//! [`Bot::shared`] for world/player state and pushes [`Command`]s back.
#![forbid(unsafe_code)]


pub mod bot;
pub mod events;
pub mod path;
pub mod physics;
pub mod state;

pub use bot::{ping, split_addr, Auth, Bot, BotConfig, BotError, BotShared, TICK_MS};
pub use events::{BlockChange, ClickMode, Command, Event, Face, Hand, Task};
pub use physics::{look_vector, pitch_to, yaw_to};
pub use state::{
    ChatEntry, Container, Entity, Input, ItemStack, PlayerInfo, PlayerState, Snapshot, Uuid, Vec3,
    PLAYER_INVENTORY_SLOTS,
};

/// Re-exported so downstream crates only need one dependency.
pub use menace_protocol::ProtocolVersion;
pub use menace_world as world;
