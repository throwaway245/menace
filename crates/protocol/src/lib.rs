//! `menace-protocol` — the Minecraft Java Edition wire protocol, written from
//! scratch for protocol version **763 (Minecraft 1.20.1)**.
//!
//! Layers, bottom up:
//!
//! * [`buf`] — primitive encodings: VarInt/VarLong, strings, positions, UUIDs…
//! * [`conn`] — TCP framing, zlib compression, AES-CFB8 stream encryption
//! * [`crypt`] — the online-mode login handshake primitives
//! * [`chunk`] — paletted-container chunk section decoding
//! * [`packets`] — typed clientbound packets
//! * [`serverbound`] — builders for every packet a client needs to send
//! * [`status`] — the server list ping (works against any server, no login)
//!
//! ```no_run
//! use menace_protocol::{status, ProtocolVersion};
//! let info = status::ping("localhost:25565", ProtocolVersion::V1_20_1).unwrap();
//! println!("{} — {}/{} players", info.description, info.players_online, info.players_max);
//! ```
#![forbid(unsafe_code)]


pub mod buf;
pub mod chunk;
pub mod conn;
pub mod crypt;
pub mod ids;
pub mod packets;
pub mod serverbound;
pub mod status;

pub use buf::{ProtoError, Reader, Result, Writer};
pub use conn::Connection;
pub use chunk::ChunkData;
pub use ids::clientbound;
pub use packets::{ChatMessage, DimensionInfo, JoinGame, Packet, StatusResponse};

/// The protocol versions this crate understands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocolVersion {
    V1_20_1,
}

impl ProtocolVersion {
    pub const fn number(self) -> i32 {
        match self {
            ProtocolVersion::V1_20_1 => 763,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            ProtocolVersion::V1_20_1 => "1.20.1",
        }
    }
}

impl Default for ProtocolVersion {
    fn default() -> Self {
        ProtocolVersion::V1_20_1
    }
}

impl std::fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (protocol {})", self.name(), self.number())
    }
}
