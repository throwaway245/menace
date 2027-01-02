//! The client: connect, log in, then run a 20 TPS loop that keeps the world and
//! player state in sync and executes [`Command`]s.
//!
//! Threading model (deliberately simple, and `std`-only):
//!
//! ```text
//!   your program / browser gateway        bot tick thread (owns the socket)
//!   ------------------------------        ----------------------------------
//!   bot.say("hi")            --Command-->  command queue
//!   bot.world().read()        <--state---  Arc<RwLock<World>>   (shared)
//!   bot.next_event()          <---Event---  event queue
//! ```
//!
//! One thread owns the `TcpStream`; reads use a short socket timeout so the same
//! thread can also run physics ticks.  That keeps every piece of mutable
//! protocol state (compression, encryption, sequence numbers) on one thread and
//! makes the library trivially `Send + Sync` from the outside.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use menace_protocol::conn::Connection;
use menace_protocol::packets::{play_packet, Packet, StatusResponse};
use menace_protocol::serverbound as sb;
use menace_protocol::ProtocolVersion;

/// `Resource Pack` answers.  The default is to *ignore* the push entirely
/// (send nothing): live testing against Knight Network's custom cores showed
/// that **any** status response — decline, accept, or loaded, alone or
/// combined — makes those backends drop the connection with an internal
/// error within a second, while ignoring the push joins survival and
/// skyblock cleanly.  Servers that stall waiting for an answer can be
/// handled by setting `MENACE_PACK_MODE=accept` (accept now, loaded after
/// `MENACE_PACK_DELAY_MS`).  Declining real packs is useless to a bot
/// anyway: menus render from in-world data, not from the pack.
const RESOURCE_PACK_ACCEPTED: i32 = 2;
const RESOURCE_PACK_LOADED: i32 = 3;
const RESOURCE_PACK_DECLINED: i32 = 0;

/// How to answer a server resource-pack push.  Env-tunable for live-server
/// experiments (`MENACE_PACK_MODE=accept|decline|ignore|loaded|acceptloaded`,
/// delay via `MENACE_PACK_DELAY_MS`); the default is the historical
/// accept-now / loaded-after-3s behaviour.
fn pack_mode() -> String {
    std::env::var("MENACE_PACK_MODE").unwrap_or_else(|_| "ignore".into())
}
fn pack_delay() -> std::time::Duration {
    let ms: u64 = std::env::var("MENACE_PACK_DELAY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);
    std::time::Duration::from_millis(ms)
}
use menace_world::{Registries, World};

use crate::events::{BlockChange, ClickMode, Command, Event, Face, Hand, Task};
use crate::path::{self, Cell};
use crate::physics;
use crate::state::{
    ChatEntry, Container, Entity, Input, ItemStack, PlayerInfo, PlayerState, Snapshot, Uuid, Vec3,
    PLAYER_INVENTORY_SLOTS,
};

pub const TICK_MS: u64 = 50;
/// How long a blocking packet read may take before we run a physics tick.
const READ_SLICE: Duration = Duration::from_millis(10);

#[derive(Clone, Debug)]
pub enum Auth {
    /// No session server check (offline-mode / LAN servers).
    Offline,
    /// Microsoft account: the access token from
    /// `menace_auth::authenticate` plus the profile UUID. The bot posts the
    /// session join inside the Encryption Response handling (see
    /// `docs/protocol.md` — online mode).
    Microsoft { access_token: String, uuid: u128 },
}

#[derive(Clone, Debug)]
pub struct BotConfig {
    pub address: String,
    pub username: String,
    pub protocol: ProtocolVersion,
    pub view_distance: i8,
    pub auth: Auth,
    /// Send `Client Command: Perform Respawn` a second after dying.
    pub auto_respawn: bool,
    pub connect_timeout: Duration,
    /// How long to wait for the server's `Join Game` after `Login Success`.
    /// Raise it for slow lobby servers (Hypixel can take a while), lower it
    /// for tests.  Default 20 s.
    pub join_timeout: Duration,
    /// stop the loop when the server kicks/errors us
    pub exit_on_disconnect: bool,
    /// Emit [`Event::Tick`] every 1/20 s.  Off by default: the tick stream is
    /// 20 messages a second and most consumers only care about world changes.
    pub tick_events: bool,
}

impl Default for BotConfig {
    fn default() -> Self {
        BotConfig {
            address: "localhost:25565".into(),
            username: "Menace".into(),
            protocol: ProtocolVersion::V1_20_1,
            view_distance: 8,
            auth: Auth::Offline,
            auto_respawn: true,
            connect_timeout: Duration::from_secs(10),
            join_timeout: Duration::from_secs(20),
            exit_on_disconnect: false,
            tick_events: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotError {
    Protocol(String),
    Rejected(String),
    Auth(String),
    Io(String),
}

impl std::fmt::Display for BotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BotError::Protocol(e) => write!(f, "protocol error: {e}"),
            BotError::Rejected(e) => write!(f, "server rejected the login: {e}"),
            BotError::Auth(e) => write!(f, "authentication error: {e}"),
            BotError::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

impl std::error::Error for BotError {}

impl From<menace_protocol::ProtoError> for BotError {
    fn from(e: menace_protocol::ProtoError) -> Self {
        if e.0.contains("timed out") {
            BotError::Io(e.0)
        } else {
            BotError::Protocol(e.0)
        }
    }
}

/// State shared between the tick thread, the gateway and your program.
/// Bumped every iteration of the packet loop; a stalled value means the loop is
/// blocked.  Set `MENACE_DEBUG=1` on the CLI to have the gateway print it.
pub static LOOP_HEARTBEAT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// What the packet loop is doing right now (see `stage` constants below).
pub static LOOP_STAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Finer-grained marker used by the watchdog to see exactly which lock a stuck
/// loop is waiting for.
pub static LOCK_TRACE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[inline]
fn trace(code: u64) {
    LOCK_TRACE.store(code, Ordering::Relaxed);
}

pub mod stage {
    pub const COMMANDS: u64 = 1;
    pub const READ: u64 = 2;
    pub const HANDLE: u64 = 3;
    pub const TICK: u64 = 4;
}

pub struct BotShared {
    pub world: RwLock<World>,
    pub state: RwLock<PlayerState>,
    pub entities: RwLock<HashMap<i32, Entity>>,
    pub players: RwLock<HashMap<Uuid, PlayerInfo>>,
    pub chat: RwLock<VecDeque<ChatEntry>>,
    /// chunks created or modified since the gateway last drained this list
    pub dirty_chunks: Mutex<Vec<(i32, i32)>>,
    pub block_changes: Mutex<Vec<BlockChange>>,
    pub connected: AtomicBool,
    pub tick: AtomicU64,
    pub chat_seq: AtomicU64,
    /// last keep-alive round trip, in ms
    pub latency: AtomicI32,
    pub protocol: ProtocolVersion,
    /// features the server advertised (bundle delimiter etc.)
    pub feature_flags: RwLock<Vec<String>>,
    /// a resource pack we accepted; its `SUCCESSFULLY_LOADED` answer is sent
    /// by the tick path a few seconds later (see the `ResourcePack` handler)
    pub pack_pending: Mutex<Option<(u128, Instant)>>,
    /// set on every `Join Game` (fresh join or proxy server switch); while it
    /// stands the client holds back all position packets until the server has
    /// told us where we are.  A vanilla client behaves exactly like this —
    /// sending physics state from a *previous* server straight into a new
    /// backend's join handler crashes several custom cores.
    pub awaiting_sync: AtomicBool,
}

impl BotShared {
    fn new(protocol: ProtocolVersion) -> Arc<BotShared> {
        Arc::new(BotShared {
            world: RwLock::new(World::default()),
            state: RwLock::new(PlayerState::default()),
            entities: RwLock::new(HashMap::new()),
            players: RwLock::new(HashMap::new()),
            chat: RwLock::new(VecDeque::new()),
            dirty_chunks: Mutex::new(Vec::new()),
            block_changes: Mutex::new(Vec::new()),
            connected: AtomicBool::new(false),
            pack_pending: Mutex::new(None),
            awaiting_sync: AtomicBool::new(false),
            tick: AtomicU64::new(0),
            chat_seq: AtomicU64::new(0),
            latency: AtomicI32::new(0),
            protocol,
            feature_flags: RwLock::new(Vec::new()),
        })
    }

    pub fn snapshot(&self) -> Snapshot {
        // Each guard is taken and released on its own line on purpose: a struct
        // literal would keep all three guards alive until the end of the
        // statement, which invites lock-order deadlocks between readers.
        let player = self.state.read().unwrap().clone();
        let entities = self.entities.read().unwrap().clone();
        let players = self.players.read().unwrap().clone();
        let world_time = player.world_time;
        Snapshot {
            player,
            entities,
            players,
            world_time,
        }
    }

    /// Take the set of chunks that changed since the last call.
    pub fn take_dirty_chunks(&self) -> Vec<(i32, i32)> {
        let mut guard = self.dirty_chunks.lock().unwrap();
        std::mem::take(&mut *guard)
    }

    pub fn take_block_changes(&self) -> Vec<BlockChange> {
        let mut guard = self.block_changes.lock().unwrap();
        std::mem::take(&mut *guard)
    }

    fn mark_chunk_dirty(&self, x: i32, z: i32) {
        let mut guard = self.dirty_chunks.lock().unwrap();
        if !guard.contains(&(x, z)) {
            guard.push((x, z));
        }
    }
}

/// A handle to a running client.  All methods take `&self`.
pub struct Bot {
    shared: Arc<BotShared>,
    cmd_tx: Sender<Command>,
    events: Mutex<Receiver<Event>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    config: BotConfig,
}

impl Bot {
    /// Connect, log in, wait for `Join Game`, then start the tick thread.
    pub fn connect(config: BotConfig) -> Result<Bot, BotError> {
        let shared = BotShared::new(config.protocol);
        // Measure the server-list round trip up front.  The play state has no
        // ping the client may initiate, so this is the honest latency number we
        // can report until the first KeepAlive/pong.
        let measured_latency = menace_protocol::status::ping_with_timeout(
            &config.address,
            config.protocol,
            Duration::from_secs(5),
        )
        .ok()
        .and_then(|ping| ping.latency_ms);
        if let Some(ms) = measured_latency {
            shared.latency.store(ms as i32, Ordering::SeqCst);
        }
        let mut conn = Connection::connect(
            ResolvedAddr(&config.address),
            config.connect_timeout,
        )
        .map_err(|e| BotError::Io(e.0))?;
        conn.set_read_timeout(Some(Duration::from_secs(20)))?;

        let (host, port) = split_addr(&config.address);
        let (id, payload) = sb::handshake(config.protocol.number(), &host, port, 2);
        conn.write_packet(id, &payload)?;
        let (id, payload) = match &config.auth {
            Auth::Offline => sb::login_start(&config.username, None),
            Auth::Microsoft { uuid, .. } => sb::login_start(&config.username, Some(*uuid)),
        };
        conn.write_packet(id, &payload)?;

        // ---- login-state loop
        loop {
            let body = match conn.read_packet() {
                Ok(b) => b,
                Err(e) => return Err(BotError::Io(format!("during login: {}", e.0))),
            };
            let mut r = menace_protocol::Reader::new(&body);
            let packet_id = r.varint()?;
            let data = r.rest();
            trace_packet("login", packet_id, data.len());
            let packet = menace_protocol::packets::login_packet(packet_id, data)?;
            match packet {
                Packet::SetCompression { threshold } => {
                    conn.set_compression(threshold);
                }
                Packet::EncryptionRequest {
                    server_id,
                    public_key,
                    verify_token,
                } => {
                    let secret = menace_protocol::crypt::random_secret()?;
                    // Online mode: the client posts the session join before
                    // encryption starts. Offline mode does not post anything —
                    // there is no session server to prove ownership to.
                    if let Auth::Microsoft {
                        access_token,
                        uuid,
                    } = &config.auth
                    {
                        let server_hash =
                            menace_protocol::crypt::server_hash(&server_id, &secret, &public_key);
                        menace_auth::session_join(access_token, &format!("{uuid:032x}"), &server_hash)
                            .map_err(|e| BotError::Auth(e.to_string()))?;
                    }
                    let enc_secret = menace_protocol::crypt::rsa_encrypt(&public_key, &secret)?;
                    let enc_token =
                        menace_protocol::crypt::rsa_encrypt(&public_key, &verify_token)?;
                    let (id, payload) = sb::encryption_response(&enc_secret, &enc_token);
                    conn.write_packet(id, &payload)?;
                    conn.enable_encryption(&secret);
                }
                Packet::LoginPluginRequest { message_id, .. } => {
                    let (id, payload) = sb::login_plugin_response(message_id, None);
                    conn.write_packet(id, &payload)?;
                }
                Packet::DisconnectLogin { reason } => {
                    return Err(BotError::Rejected(reason.plain));
                }
                Packet::LoginSuccess { uuid, username, .. } => {
                    let mut st = shared.state.write().unwrap();
                    st.uuid = Some(uuid);
                    st.username = username;
                    break;
                }
                // anything else in the login state is informational
                _ => {}
            }
        }

        let (cmd_tx, cmd_rx) = channel();
        let (ev_tx, ev_rx) = channel();

        // ---- play state: wait for Join Game so the caller gets a usable bot
        // Short read slices so the join deadline is enforced even when the
        // server goes silent: read_packet only returns (or errors) on a read
        // event, so a 20 s timeout would stall past the deadline.
        conn.set_read_timeout(Some(Duration::from_millis(250)))?;
        let deadline = Instant::now() + config.join_timeout;
        loop {
            if Instant::now() > deadline {
                return Err(BotError::Protocol("timed out waiting for Join Game".into()));
            }
            let body = match conn.read_packet() {
                Ok(b) => b,
                Err(e) if e.0 == "read timed out" => continue,
                Err(e) => return Err(BotError::Io(format!("during join: {}", e.0))),
            };
            let mut r = menace_protocol::Reader::new(&body);
            let packet_id = r.varint()?;
            let data = r.rest();
            trace_packet("play", packet_id, data.len());
            let packet = play_packet(packet_id, data, 24)?;
            match packet {
                Packet::JoinGame(game) => {
                    // Single code path: handle_packet does all the
                    // world/state bookkeeping (including a world.clear()).
                    handle_packet(&shared, Packet::JoinGame(game), &mut conn, &ev_tx)?;
                    let mut st = shared.state.write().unwrap();
                    st.connected = true;
                    shared.connected.store(true, Ordering::SeqCst);
                    break;
                }
                Packet::Disconnect { reason } => {
                    return Err(BotError::Rejected(reason.plain));
                }
                other => {
                    handle_packet(&shared, other, &mut conn, &ev_tx)?;
                }
            }
        }

        let loop_shared = Arc::clone(&shared);
        let thread_config = config.clone();
        conn.set_read_timeout(Some(READ_SLICE))?;

        // Send Client Information. The server uses the requested view distance
        // to decide which entities this client is told about; without this
        // packet only entities right next to the player were ever tracked.
        let info = sb::ClientInformation {
            view_distance: config.view_distance,
            ..Default::default()
        };
        let (info_id, info_payload) = sb::client_information(&info);
        conn.write_packet(info_id, &info_payload)?;
        // vanilla announces its brand right after joining; some cores check it
        let mut brand = Vec::with_capacity(16);
        brand.push(7u8);
        brand.extend_from_slice(b"vanilla");
        let (bid, bp) = sb::plugin_message("minecraft:brand", &brand);
        conn.write_packet(bid, &bp)?;

        let handle = std::thread::Builder::new()
            .name("menace-bot".into())
            .spawn(move || {
                run_loop(loop_shared, conn, cmd_rx, ev_tx, thread_config);
            })
            .map_err(|e| BotError::Io(e.to_string()))?;

        Ok(Bot {
            shared,
            cmd_tx,
            events: Mutex::new(ev_rx),
            thread: Mutex::new(Some(handle)),
            config,
        })
    }

    pub fn config(&self) -> &BotConfig {
        &self.config
    }

    pub fn shared(&self) -> &Arc<BotShared> {
        &self.shared
    }

    pub fn world(&self) -> std::sync::RwLockReadGuard<'_, World> {
        self.shared.world.read().unwrap()
    }

    pub fn state(&self) -> PlayerState {
        self.shared.state.read().unwrap().clone()
    }

    pub fn players(&self) -> Vec<PlayerInfo> {
        self.shared.players.read().unwrap().values().cloned().collect()
    }

    pub fn snapshot(&self) -> Snapshot {
        self.shared.snapshot()
    }

    pub fn is_connected(&self) -> bool {
        self.shared.connected.load(Ordering::SeqCst)
    }

    pub fn tick(&self) -> u64 {
        self.shared.tick.load(Ordering::SeqCst)
    }

    pub fn latency_ms(&self) -> i32 {
        self.shared.latency.load(Ordering::SeqCst)
    }

    // ---- events -----------------------------------------------------------

    /// Blocking read of the next event.
    pub fn next_event(&self) -> Option<Event> {
        self.events.lock().unwrap().recv().ok()
    }

    pub fn next_event_timeout(&self, timeout: Duration) -> Option<Event> {
        self.events.lock().unwrap().recv_timeout(timeout).ok()
    }

    pub fn poll_event(&self) -> Option<Event> {
        match self.events.lock().unwrap().try_recv() {
            Ok(e) => Some(e),
            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => None,
        }
    }

    /// Drain everything currently queued (non-blocking).
    pub fn drain_events(&self) -> Vec<Event> {
        let rx = self.events.lock().unwrap();
        let mut out = Vec::new();
        while let Ok(e) = rx.try_recv() {
            out.push(e);
        }
        out
    }

    // ---- commands ---------------------------------------------------------

    pub fn send(&self, command: Command) -> bool {
        self.cmd_tx.send(command).is_ok()
    }

    pub fn set_input(&self, input: Input) {
        self.send(Command::SetInput(input));
    }

    pub fn clear_input(&self) {
        self.send(Command::SetInput(Input::default()));
    }

    pub fn goto(&self, x: f64, z: f64) {
        self.send(Command::Goto {
            x,
            z,
            tolerance: 0.6,
        });
    }

    /// Start a click order: walk to a block, attack an entity, or use a block.
    pub fn order(&self, task: Task) {
        self.send(Command::Order(task));
    }

    /// Drop the current click order.
    pub fn cancel_order(&self) {
        self.send(Command::CancelOrder);
    }

    pub fn look(&self, yaw: f32, pitch: f32) {
        self.send(Command::Look { yaw, pitch });
    }

    pub fn look_at(&self, x: f64, y: f64, z: f64) {
        self.send(Command::LookAt { x, y, z });
    }

    pub fn say(&self, message: impl Into<String>) {
        self.send(Command::Say(message.into()));
    }

    /// Run a server command (without the leading slash).
    pub fn perform(&self, command: impl Into<String>) {
        self.send(Command::Perform(command.into()));
    }

    pub fn break_block(&self, x: i32, y: i32, z: i32) {
        self.send(Command::BreakBlock { x, y, z });
    }

    pub fn place_block(&self, x: i32, y: i32, z: i32, face: Face) {
        self.place_block_with_cursor(x, y, z, face, (0.5, 0.5, 0.5));
    }

    /// Place/use on a block face at an exact hit position inside the block
    /// (0..1 per axis).  The cursor matters: slabs, stairs and the like
    /// orient/connect by where on the face they were clicked.
    pub fn place_block_with_cursor(
        &self,
        x: i32,
        y: i32,
        z: i32,
        face: Face,
        cursor: (f32, f32, f32),
    ) {
        self.place_block_with_cursor_hand(x, y, z, face, cursor, false);
    }

    /// Like [`Bot::place_block_with_cursor`] but with an explicit hand
    /// (off-hand placement when the main hand is empty, like vanilla).
    pub fn place_block_with_cursor_hand(
        &self,
        x: i32,
        y: i32,
        z: i32,
        face: Face,
        cursor: (f32, f32, f32),
        offhand: bool,
    ) {
        let hand = if offhand { Hand::Off } else { Hand::Main };
        self.send(Command::PlaceBlock { x, y, z, face, cursor, hand });
    }

    /// Drop the held item (Q): one item, or the whole stack with `all`.
    pub fn drop_held_item(&self, all: bool) {
        self.send(Command::DropItem { all });
    }

    pub fn attack(&self, entity_id: i32) {
        self.send(Command::Attack { entity_id });
    }

    pub fn swing(&self) {
        self.send(Command::Swing(Hand::Main));
    }

    pub fn swing_hand(&self, hand: Hand) {
        self.send(Command::Swing(hand));
    }

    /// "Use" the held item (right-click in the air) — opens server GUIs like
    /// Hypixel's game-menu compass.
    pub fn use_item(&self, hand: Hand) {
        self.send(Command::UseItem(hand));
    }

    pub fn jump(&self) {
        self.send(Command::Jump);
    }

    pub fn set_flying(&self, flying: bool) {
        self.send(Command::SetFlying(flying));
    }

    /// Right-click an entity without attacking it (trade with a villager,
    /// mount a horse, open a boat, …).
    pub fn use_entity(&self, entity_id: i32, hand: Hand) {
        self.send(Command::UseEntity { entity_id, hand });
    }

    /// Ask the server for a different view distance, in chunks (2–32).  The
    /// server may clamp or ignore the request.
    pub fn set_view_distance(&self, distance: i8) {
        self.send(Command::SetViewDistance(distance));
    }

    pub fn view_distance(&self) -> i8 {
        self.config.view_distance
    }

    /// Put an item into a hotbar slot using the creative-mode protocol.
    pub fn creative_slot(&self, slot: i8, item: impl Into<String>, count: i8) {
        self.send(Command::CreativeSlot {
            slot,
            item: item.into(),
            count,
        });
    }

    pub fn set_held_slot(&self, slot: i8) {
        self.send(Command::SetHeldSlot(slot));
    }

    /// The full player inventory (window 0) in the server's slot numbering:
    /// 0 crafting result, 1–4 crafting grid, 5–8 armor, 9–35 main inventory,
    /// 36–44 hotbar, 45 off-hand.
    pub fn inventory(&self) -> Vec<ItemStack> {
        self.shared.state.read().unwrap().inventory.clone()
    }

    /// The container the bot currently has open, if any.  Open one by sending
    /// the [`Task::Use`] click order for the block (right-clicking a chest).
    pub fn container(&self) -> Option<Container> {
        self.shared
            .state
            .read()
            .unwrap()
            .container
            .clone()
    }

    /// Press a slot in an open container, vanilla-click style.  Common uses:
    /// `click_container(id, slot, 1, ClickMode::QuickMove)` shift-clicks a
    /// stack across the window; `click_container(id, slot, 0,
    /// ClickMode::Pickup)` picks it up onto the cursor.
    pub fn click_container(&self, window_id: u8, slot: i16, button: i8, mode: ClickMode) {
        self.send(Command::ClickContainer {
            window_id,
            slot,
            button,
            mode,
        });
    }

    /// Close the open container (no-op when nothing is open).
    pub fn close_container(&self) {
        self.send(Command::CloseContainer);
    }

    pub fn respawn(&self) {
        self.send(Command::Respawn);
    }

    pub fn raw(&self, id: i32, payload: Vec<u8>) {
        self.send(Command::Raw { id, payload });
    }

    /// Ask for an [`Event::Snapshot`].
    pub fn request_snapshot(&self) {
        self.send(Command::Ping);
    }

    /// Stop the loop and close the socket.  Idempotent.
    pub fn disconnect(&self) {
        self.shared.connected.store(false, Ordering::SeqCst);
        let _ = self.cmd_tx.send(Command::Disconnect);
        if let Some(handle) = self.thread.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Bot {
    fn drop(&mut self) {
        if self.shared.connected.load(Ordering::SeqCst) {
            let _ = self.cmd_tx.send(Command::Disconnect);
        }
        if let Some(handle) = self.thread.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

// ---------------------------------------------------------------------------
// the loop
// ---------------------------------------------------------------------------

struct LoopState {
    goto: Option<(f64, f64, f64)>,
    input: Input,
    sprint: bool,
    sneak: bool,
    flying: bool,
    sequence: i32,
    last_move_sent: Option<(Vec3, f32, f32, bool)>,
    /// last Player Input bitfield sent (None = nothing sent yet)
    last_input_flags: Option<i32>,
    /// ticks since a rotation-bearing packet (POSROT/ROT) was sent;
    /// drives the periodic POSROT refresh (see tick_once)
    ticks_since_posrot: u32,
    ticks_since_send: u32,
    /// an in-progress block break: (position, started, duration)
    digging: Option<((i32, i32, i32), Instant, Duration)>,
    /// the active click order, if any
    task: Option<Task>,
    /// waypoints of the current path, nearest first
    path: VecDeque<Cell>,
    /// ticks until the path is recomputed (0 = never, only when empty)
    repath_in: u32,
    /// ticks until the next swing is allowed while attacking
    attack_cd: u32,
    /// where we were when the stuck counter last reset
    stuck_anchor: Vec3,
    stuck_ticks: u32,
    /// mirror of the config flags the tick path needs
    tick_events: bool,
    auto_respawn: bool,
    /// when set, the tick at or after this instant sends a respawn request
    respawn_at: Option<Instant>,
}

fn run_loop(
    shared: Arc<BotShared>,
    mut conn: Connection,
    cmd_rx: Receiver<Command>,
    ev_tx: Sender<Event>,
    config: BotConfig,
) {
    let mut st = LoopState {
        goto: None,
        input: Input::default(),
        sprint: false,
        sneak: false,
        flying: shared.state.read().unwrap().flying,
        sequence: 0,
        last_move_sent: None,
        last_input_flags: None,
        ticks_since_posrot: 0,
        ticks_since_send: 0,
        digging: None,
        task: None,
        path: VecDeque::new(),
        repath_in: 0,
        attack_cd: 0,
        stuck_anchor: Vec3::default(),
        stuck_ticks: 0,
        tick_events: config.tick_events,
        auto_respawn: config.auto_respawn,
        respawn_at: None,
    };
    let mut last_tick = Instant::now();
    let mut running = true;

    let _ = ev_tx.send(Event::Connected {
        address: config.address.clone(),
    });
    {
        let s = shared.state.read().unwrap();
        let _ = ev_tx.send(Event::Joined {
            username: s.username.clone(),
            entity_id: s.entity_id,
            gamemode: s.gamemode,
            dimension: s.dimension.clone(),
            position: s.position,
        });
    }

    while running {
        LOOP_HEARTBEAT.fetch_add(1, Ordering::Relaxed);
        // ---- commands
        LOOP_STAGE.store(stage::COMMANDS, Ordering::Relaxed);
        loop {
            match cmd_rx.try_recv() {
                Ok(cmd) => {
                    if !handle_command(&shared, &mut conn, &mut st, cmd, &ev_tx) {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if !running {
            break;
        }

        // ---- packets (short blocking read)
        LOOP_STAGE.store(stage::READ, Ordering::Relaxed);
        match conn.read_packet() {
            Ok(body) => {
                let mut r = menace_protocol::Reader::new(&body);
                match r.varint() {
                    Ok(packet_id) => {
                        let data = r.rest();
                        trace_packet("play", packet_id, data.len());
                        if std::env::var_os("MENACE_TRACE").is_some()
                            && (packet_id == 0x24 || packet_id == 0x3A)
                        {
                            eprintln!(
                                "[play] 0x{packet_id:02X} head: {:02x?}",
                                &data[..data.len().min(48)]
                            );
                        }
                        let sections = shared.world.read().unwrap().section_count().max(1);
                        match play_packet(packet_id, data, sections) {
                            Ok(Packet::KeepAlive(id)) => {
                                // vanilla kicks clients that do not answer
                                let (pid, payload) = sb::keep_alive(id);
                                let _ = conn.write_packet(pid, &payload);
                            }
                            Ok(Packet::Disconnect { reason }) => {
                                let _ = ev_tx.send(Event::Disconnected {
                                    reason: reason.plain.clone(),
                                });
                                shared.connected.store(false, Ordering::SeqCst);
                                running = false;
                            }
                            Ok(packet) => {
                                LOOP_STAGE.store(stage::HANDLE, Ordering::Relaxed);
                                if let Err(e) = handle_packet(&shared, packet, &mut conn, &ev_tx) {
                                    let _ = ev_tx.send(Event::Error(format!("{e}")));
                                }
                            }
                            Err(e) => {
                                if let Ok(dir) = std::env::var("MENACE_DUMP_DIR") {
                                    let path = format!("{dir}/bad-0x{packet_id:02X}.bin");
                                    let _ = std::fs::write(&path, data);
                                    let _ = ev_tx.send(Event::Error(format!(
                                        "dumped 0x{packet_id:02X} ({} bytes) to {path}: {e}",
                                        data.len()
                                    )));
                                }
                                let _ = ev_tx.send(Event::Error(format!(
                                    "failed to parse packet 0x{packet_id:02X}: {e}"
                                )));
                            }
                        }
                    }
                    Err(e) => {
                        let _ = ev_tx.send(Event::Error(format!("bad packet header: {e}")));
                    }
                }
            }
            Err(e) => {
                // "read timed out" just means no packet arrived this tick
                if !e.0.contains("timed out") {
                    let _ = ev_tx.send(Event::Disconnected { reason: e.0.clone() });
                    shared.connected.store(false, Ordering::SeqCst);
                    break;
                }
            }
        }

        // ---- physics at 20 TPS
        if last_tick.elapsed() >= Duration::from_millis(TICK_MS) {
            last_tick += Duration::from_millis(TICK_MS);
            if last_tick.elapsed() > Duration::from_millis(TICK_MS * 4) {
                last_tick = Instant::now(); // we fell behind; resync
            }
            LOOP_STAGE.store(stage::TICK, Ordering::Relaxed);
            tick_once(&shared, &mut conn, &mut st, &ev_tx);
            shared.tick.fetch_add(1, Ordering::SeqCst);
        }

    }

    shared.connected.store(false, Ordering::SeqCst);
    conn.shutdown();
    let _ = ev_tx.send(Event::Closed);
}

/// Vanilla keeps the player frozen until the chunk it stands in has arrived.
/// Mirroring that here avoids "moved wrongly" corrections (and falling through
/// a world that has not been sent yet).
fn ready_to_move(shared: &BotShared) -> bool {
    trace(10);
    let state = shared.state.read().unwrap();
    if !state.has_position {
        return false;
    }
    let (bx, _, bz) = state.position.block();
    trace(11);
    let world = shared.world.read().unwrap();
    trace(12);
    world.chunks.contains_key(&(bx >> 4, bz >> 4))
}

/// Complete an in-progress survival dig once its time is up, and mirror the
/// current dig target + progress into shared state so the web viewer can draw
/// the matching crack overlay.
fn poll_digging(shared: &Arc<BotShared>, conn: &mut Connection, st: &mut LoopState) {
    let Some(((x, y, z), started, duration)) = st.digging else {
        return;
    };
    let elapsed = started.elapsed();
    if elapsed >= duration {
        st.sequence += 1;
        let (id, payload) = sb::player_action(2, x, y, z, 1, st.sequence);
        let _ = conn.write_packet(id, &payload);
        let (id, payload) = sb::swing_arm(0);
        let _ = conn.write_packet(id, &payload);
        st.digging = None;
        shared.state.write().unwrap().digging = None;
    } else {
        let progress = elapsed.as_secs_f32() / duration.as_secs_f32();
        shared.state.write().unwrap().digging = Some((x, y, z, progress));
    }
}

fn tick_once(
    shared: &Arc<BotShared>,
    conn: &mut Connection,
    st: &mut LoopState,
    ev_tx: &Sender<Event>,
) {
    poll_digging(shared, conn, st);

    // resource pack: send the delayed "successfully loaded" answer
    let due = shared
        .pack_pending
        .lock()
        .unwrap()
        .filter(|(_, at)| Instant::now() >= *at);
    if let Some((uuid, _)) = due {
        *shared.pack_pending.lock().unwrap() = None;
        let (id, payload) = sb::resource_pack_response(uuid, RESOURCE_PACK_LOADED);
        let _ = conn.write_packet(id, &payload);
    }

    // Auto-respawn: wait a second after death, then ask the server.  The
    // request is sent once per death; a successful respawn flips `alive` back
    // and clears the timer.
    {
        let alive = shared.state.read().unwrap().alive;
        if !alive && st.auto_respawn {
            if st.respawn_at.is_none() {
                st.respawn_at = Some(Instant::now() + Duration::from_secs(1));
            }
        } else if alive {
            st.respawn_at = None;
        }
        if let Some(at) = st.respawn_at {
            if Instant::now() >= at {
                let (id, payload) = sb::client_command(0);
                let _ = conn.write_packet(id, &payload);
                st.respawn_at = None;
            }
        }
    }

    if !ready_to_move(shared) {
        send_tick(shared, st, ev_tx);
        return;
    }

    // resolve a pending Goto into movement input
    let mut input = st.input;
    if st.task.is_some() {
        input = drive_task(shared, conn, st);
    } else if let Some((tx, tz, tolerance)) = st.goto {
        trace(13);
        let (pos, on_ground) = {
            let state = shared.state.read().unwrap();
            (state.position, state.on_ground)
        };
        let target = Vec3::new(tx, pos.y, tz);
        if pos.horizontal_distance_to(target) <= tolerance {
            st.goto = None;
            st.path.clear();
            input = Input::default();
        } else {
            // Follow an A* route (same machinery as drive_task) instead
            // of beelining: direct steering wedges forever on any
            // obstacle it cannot hop (fences, two-block rises), which
            // made long gotos useless.  The planner searches a box
            // around us, so for far goals we plan to a frontier cell
            // ~70 blocks out towards the target and replan as we go.
            st.repath_in = st.repath_in.saturating_sub(1);
            if st.path.is_empty() && st.repath_in == 0 {
                let feet = pos.block();
                let goal = move |c: Cell| {
                    let within = ((c.0 as f64 + 0.5) - tx).abs() <= tolerance
                        && ((c.2 as f64 + 0.5) - tz).abs() <= tolerance;
                    let dx = (c.0 - feet.0) as f64;
                    let dz = (c.2 - feet.2) as f64;
                    within || (dx * dx + dz * dz) >= 70.0 * 70.0
                };
                let found = {
                    let world = shared.world.read().unwrap();
                    path::find_path(&world, feet, (tx, pos.y, tz), goal, 20000)
                };
                match found {
                    Some(cells) => {
                        st.path = cells.into();
                        st.repath_in = 20;
                    }
                    None => {
                        // No route in range right now (unloaded chunks,
                        // dead end): back off and direct-seek meanwhile.
                        st.repath_in = 20;
                    }
                }
            }
            // stuck detection (shared fields with drive_task): no real
            // progress for a while -> fresh route, then give up.
            // horizontal only: hopping in place against a wall bobs y
        // enough to reset a 3D distance check forever
        if pos.horizontal_distance_to(st.stuck_anchor) > 0.3 {
                st.stuck_anchor = pos;
                st.stuck_ticks = 0;
            } else {
                st.stuck_ticks += 1;
                if st.stuck_ticks == 20 {
                    st.path.clear();
                }
                if st.stuck_ticks >= STUCK_TICKS {
                    st.goto = None;
                    st.path.clear();
                }
            }
            // drop waypoints we are already standing on
            while let Some(&(nx, _, nz)) = st.path.front() {
                let here = Vec3::new(nx as f64 + 0.5, pos.y, nz as f64 + 0.5);
                if pos.horizontal_distance_to(here) < 0.4 {
                    st.path.pop_front();
                } else {
                    break;
                }
            }
            let feet = pos.block();
            if let Some(&(nx, ny, nz)) = st.path.front() {
                let next = Vec3::new(nx as f64 + 0.5, pos.y, nz as f64 + 0.5);
                input.yaw = Some(physics::yaw_to(pos, next));
                input.forward = 1.0;
                // climbing a block: jump as soon as we are on the ground
                input.jump = ny > feet.1 && on_ground;
            } else {
                // no route available: direct seek with obstacle hop
                input.yaw = Some(physics::yaw_to(pos, target));
                input.forward = 1.0;
                let look = physics::look_vector(input.yaw.unwrap(), 0.0);
                let ahead = Vec3::new(pos.x + look.0 * 0.7, pos.y, pos.z + look.2 * 0.7);
                let (bx, by, bz) = ahead.block();
                input.jump = shared.world.read().unwrap().is_solid(bx, by, bz);
            }
        }
    }
    input.sprint = st.sprint;
    input.sneak = st.sneak;

    // Optional yaw rate limit (off by default; MENACE_YAW_RATE=<deg>
    // per tick): snap-turns while moving are handled by sending
    // POS-only packets (see packet selection below), so no smoothing
    // is needed for Grim; kept for diagnosis.
    if let Some(target_yaw) = input.yaw {
        let rate: f32 = std::env::var("MENACE_YAW_RATE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.0);
        if rate > 0.0 {
            let cur = shared.state.read().unwrap().yaw;
            let mut d = (target_yaw - cur).rem_euclid(360.0);
            if d > 180.0 {
                d -= 360.0;
            }
            input.yaw = Some(cur + d.clamp(-rate, rate));
        }
    }

    // Player Input bitfield, sent whenever the key state changes (and
    // once at join): anticheats on modern backends simulate our movement
    // from these bits, so never sending it made every walk step look
    // inputless and earned endless setbacks.  Bit order: forward,
    // backward, left, right, jump, sneak, sprint.
    {
        let mut flags = 0i32;
        if input.forward > 0.01 {
            flags |= 1 << 0;
        }
        if input.forward < -0.01 {
            flags |= 1 << 1;
        }
        if input.strafe < -0.01 {
            flags |= 1 << 2;
        }
        if input.strafe > 0.01 {
            flags |= 1 << 3;
        }
        if input.jump {
            flags |= 1 << 4;
        }
        if input.sneak {
            flags |= 1 << 5;
        }
        if input.sprint {
            flags |= 1 << 6;
        }
        if st.last_input_flags != Some(flags)
            && !shared.awaiting_sync.load(Ordering::SeqCst)
            && std::env::var_os("MENACE_PLAYER_INPUT").is_some()
        {
            st.last_input_flags = Some(flags);
            let (pid, payload) = sb::player_input(flags);
            let _ = conn.write_packet(pid, &payload);
        }
    }

    // While waiting for the server's first position sync after a join, run
    // physics but keep the send-baseline pinned to the current state and send
    // nothing: we do not know where the server thinks we are yet.
    let awaiting = shared.awaiting_sync.load(Ordering::SeqCst);

    {
        trace(14);
        let world = shared.world.read().unwrap();
        trace(15);
        let mut state = shared.state.write().unwrap();
        trace(16);
        if st.flying != state.flying {
            state.flying = st.flying;
        }
        physics::tick(&world, &mut state, &input);
    };

    trace(17);
    let state = shared.state.read().unwrap().clone();
    trace(18);
    st.ticks_since_send += 1;

    if awaiting {
        // MENACE_TICK_BASELINE: forget the last sent position so the first
        // post-teleport tick emits a fresh position packet at the adopted
        // spot (vanilla behaviour) instead of assuming the server already
        // knows it (which happens when the handler's instant announce is
        // disabled).
        if std::env::var_os("MENACE_TICK_BASELINE").is_some() {
            st.last_move_sent = None;
        } else {
            st.last_move_sent = Some((state.position, state.yaw, state.pitch, state.on_ground));
        }
        st.ticks_since_send = 0;
        send_tick(shared, st, ev_tx);
        return;
    }

    // Live-server diagnosis knobs (defaults = vanilla behaviour):
    // MENACE_MOVE_DIVISOR=N sends a movement packet only every Nth tick
    // (delta accumulates in between); MENACE_FORCE_ON_GROUND=1 always
    // claims on-ground.  Used to A/B anticheat setback triggers without
    // rebuilding.
    let divisor: u32 = std::env::var("MENACE_MOVE_DIVISOR")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
        .max(1);
    if divisor > 1 && st.ticks_since_send < divisor {
        send_tick(shared, st, ev_tx);
        return;
    }
    let force_ground = std::env::var_os("MENACE_FORCE_ON_GROUND").is_some();

    // Wrap-aware yaw comparison: 359.999 -> 0.001 is a tiny turn, not a spin.
    let yaw_diff = match st.last_move_sent {
        Some((_, yaw, _, _)) => {
            let d = (yaw - state.yaw).rem_euclid(360.0);
            (d.min(360.0 - d)) > 1e-3
        }
        None => true,
    };
    let rotation_changed = yaw_diff
        || match st.last_move_sent {
            Some((_, _, pitch, _)) => (pitch - state.pitch).abs() > 1e-3,
            None => true,
        };
    let position_changed = match st.last_move_sent {
        Some((p, _, _, _)) => p.distance_to(state.position) > 1e-4,
        None => true,
    };
    let ground_changed = match st.last_move_sent {
        Some((_, _, _, g)) => g != state.on_ground,
        None => true,
    };

    // Vanilla's `LocalPlayer#sendPosition` sends a movement packet *every
    // tick*, picking the smallest variant that covers what changed and
    // falling back to a bare on-ground status when nothing did.  Going
    // silent for long stretches is itself a tell (and some cores treat a
    // long silence followed by a jump as a moved-too-far), so mirror
    // vanilla: one packet per tick, smallest sufficient variant.
    let on_ground = state.on_ground || force_ground;
    // Vanilla's sendPosition picks the smallest variant covering what
    // changed (position-only when yaw is static).  This is the default:
    // sending position+rotation on every moving tick made Grim (Knight
    // backend) freeze its movement prediction after the first teleport
    // and pin every later step (verified live, A/B).  The old always-
    // POSROT behaviour remains available via MENACE_NO_VANILLA_VARIANT=1
    // for diagnosis.
    let vanilla_variant = std::env::var_os("MENACE_NO_VANILLA_VARIANT").is_none();
    // Periodic same-yaw POSROT refresh (off by default;
    // MENACE_POSROT_REFRESH=N ticks): kept as an experiment — it made
    // no difference live (Grim does not refresh its known-good from
    // same-yaw POSROT either), so the default is POS-only while moving.
    let posrot_refresh: u32 = std::env::var("MENACE_POSROT_REFRESH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let refresh_due = posrot_refresh > 0 && st.ticks_since_posrot >= posrot_refresh;
    let mut sent_posrot = false;
    // While moving we always send POS-only (vanilla-variant path):
    // a POSROT whose yaw changed since the last packet is the one
    // packet type Grim movement-checks against its (stale) predicted
    // position, and snap-turns while walking earned spawn pins
    // (verified live: turnprobe).  Yaw changes en route are carried
    // silently and transmitted by ROT once we stop; Grim never
    // checks POS-only claims, so turning walks stay accepted.
    let packet = if position_changed && (!vanilla_variant || refresh_due) {
        sent_posrot = true;
        sb::set_player_position_rotation(
            state.position.x,
            state.position.y,
            state.position.z,
            state.yaw,
            state.pitch,
            on_ground,
        )
    } else if position_changed {
        sb::set_player_position(state.position.x, state.position.y, state.position.z, on_ground)
    } else if rotation_changed {
        sent_posrot = true;
        sb::set_player_rotation(state.yaw, state.pitch, on_ground)
    } else if ground_changed {
        sb::set_player_on_ground(on_ground)
    } else {
        sb::set_player_on_ground(on_ground)
    };
    let _ = (ground_changed,);
    trace(19);
    let _ = conn.write_packet(packet.0, &packet.1);
    trace(20);
    st.last_move_sent = Some((state.position, state.yaw, state.pitch, state.on_ground));
    st.ticks_since_send = 0;
    if sent_posrot {
        st.ticks_since_posrot = 0;
    } else {
        st.ticks_since_posrot = st.ticks_since_posrot.saturating_add(1);
    }

    send_tick(shared, st, ev_tx);
}

/// Emit [`Event::Tick`] — only when the caller opted in via
/// [`BotConfig::tick_events`].  Without the opt-in the 20 Hz tick stream would
/// flood the event queue of every consumer that does not drain it constantly.
fn send_tick(shared: &Arc<BotShared>, st: &LoopState, ev_tx: &Sender<Event>) {
    if st.tick_events {
        let _ = ev_tx.send(Event::Tick {
            tick: shared.tick.load(Ordering::SeqCst),
        });
    }
}

fn handle_command(
    shared: &Arc<BotShared>,
    conn: &mut Connection,
    st: &mut LoopState,
    cmd: Command,
    ev_tx: &Sender<Event>,
) -> bool {
    match cmd {
        Command::SetInput(input) => {
            st.input = input;
            st.goto = None;
            clear_order(shared, st);
            let entity_id = shared.state.read().unwrap().entity_id;
            if input.sneak != st.sneak {
                st.sneak = input.sneak;
                let (id, payload) =
                    sb::player_command(entity_id, if input.sneak { 0 } else { 1 }, 0);
                let _ = conn.write_packet(id, &payload);
            }
            if input.sprint != st.sprint {
                st.sprint = input.sprint;
                let (id, payload) =
                    sb::player_command(entity_id, if input.sprint { 3 } else { 4 }, 0);
                let _ = conn.write_packet(id, &payload);
            }
        }
        Command::Goto { x, z, tolerance } => {
            st.goto = Some((x, z, tolerance));
        }
        Command::Order(task) => {
            st.goto = None;
            st.input = Input::default();
            st.task = Some(task);
            st.path.clear();
            st.repath_in = 0;
            st.attack_cd = 0;
            st.stuck_ticks = 0;
            st.stuck_anchor = shared.state.read().unwrap().position;
            let (kind, detail) = match task {
                Task::MoveTo { x, y, z } => ("move", format!("{x} {y} {z}")),
                Task::Attack { entity_id } => {
                    let kind = shared
                        .entities
                        .read()
                        .unwrap()
                        .get(&entity_id)
                        .map(|e| e.kind_name.clone())
                        .unwrap_or_else(|| "entity".into());
                    ("attack", kind)
                }
                Task::Use { x, y, z } => ("use", format!("{x} {y} {z}")),
            };
            let mut s = shared.state.write().unwrap();
            s.task = kind.into();
            s.task_detail = detail;
        }
        Command::CancelOrder => {
            clear_order(shared, st);
        }
        Command::CancelGoto => {
            st.goto = None;
            st.input = Input::default();
        }
        Command::Look { yaw, pitch } => {
            st.input.yaw = Some(yaw);
            st.input.pitch = Some(pitch);
        }
        Command::LookAt { x, y, z } => {
            let eye = shared.state.read().unwrap().eye();
            let target = Vec3::new(x, y, z);
            st.input.yaw = Some(physics::yaw_to(eye, target));
            st.input.pitch = Some(physics::pitch_to(eye, target));
        }
        Command::Say(msg) => {
            let (id, payload) = sb::chat_message(&msg);
            let _ = conn.write_packet(id, &payload);
        }
        Command::Perform(cmd) => {
            let (id, payload) = sb::chat_command(&cmd);
            let _ = conn.write_packet(id, &payload);
        }
        Command::BreakBlock { x, y, z } => {
            // If already digging this exact block, don't restart — that would
            // reset the timer and the block would never actually break.
            if let Some(((dx, dy, dz), _, _)) = st.digging {
                if dx == x && dy == y && dz == z {
                    return true;
                }
            }
            st.sequence += 1;
            let (id, payload) = sb::player_action(0, x, y, z, 1, st.sequence);
            let _ = conn.write_packet(id, &payload);
            let (id, payload) = sb::swing_arm(0);
            let _ = conn.write_packet(id, &payload);
            let creative = shared.state.read().unwrap().gamemode == 1;
            if creative {
                st.sequence += 1;
                let (id, payload) = sb::player_action(2, x, y, z, 1, st.sequence);
                let _ = conn.write_packet(id, &payload);
            } else {
                // survival: the server only accepts "finished digging" once the
                // block's break time has really elapsed, so hold it for a while
                st.digging = Some(((x, y, z), Instant::now(), Duration::from_millis(1200)));
                shared.state.write().unwrap().digging = Some((x, y, z, 0.0));
            }
        }
        Command::PlaceBlock { x, y, z, face, cursor, hand } => {
            st.sequence += 1;
            let (id, payload) = sb::use_item_on(
                hand as i32,
                x,
                y,
                z,
                face as i32,
                cursor,
                false,
                st.sequence,
            );
            let _ = conn.write_packet(id, &payload);
            let (id, payload) = sb::swing_arm(hand as i32);
            let _ = conn.write_packet(id, &payload);
        }
        Command::DropItem { all } => {
            // Player Action 3 = drop whole stack, 4 = drop one item.
            st.sequence += 1;
            let (id, payload) = sb::player_action(if all { 3 } else { 4 }, 0, 0, 0, 0, st.sequence);
            let _ = conn.write_packet(id, &payload);
        }
        Command::UseItem(hand) => {
            let hand_id = if hand == Hand::Main { 0 } else { 1 };
            st.sequence += 1;
            let (id, payload) = sb::use_item(hand_id, st.sequence);
            let _ = conn.write_packet(id, &payload);
            // right-clicking in the air swings the arm like vanilla does
            let (id, payload) = sb::swing_arm(hand_id);
            let _ = conn.write_packet(id, &payload);
        }
        Command::Attack { entity_id } => {
            let (id, payload) = sb::interact(entity_id, 1, None, 0);
            let _ = conn.write_packet(id, &payload);
            let (id, payload) = sb::swing_arm(0);
            let _ = conn.write_packet(id, &payload);
        }
        Command::UseEntity { entity_id, hand } => {
            let hand = if hand == Hand::Off { 1 } else { 0 };
            let (id, payload) = sb::interact(entity_id, 0, None, hand);
            let _ = conn.write_packet(id, &payload);
            let (id, payload) = sb::swing_arm(hand);
            let _ = conn.write_packet(id, &payload);
        }
        Command::SetViewDistance(distance) => {
            let distance = distance.clamp(2, 32);
            let info = sb::ClientInformation {
                view_distance: distance,
                ..Default::default()
            };
            let (id, payload) = sb::client_information(&info);
            let _ = conn.write_packet(id, &payload);
            shared.state.write().unwrap().view_distance = distance as i32;
        }
        Command::Swing(hand) => {
            let (id, payload) = sb::swing_arm(if hand == Hand::Main { 0 } else { 1 });
            let _ = conn.write_packet(id, &payload);
        }
        Command::Jump => {
            st.input.jump = true;
        }
        Command::Respawn => {
            let (id, payload) = sb::client_command(0);
            let _ = conn.write_packet(id, &payload);
        }
        Command::SetSprint(v) => {
            st.sprint = v;
            st.input.sprint = v;
            let entity_id = shared.state.read().unwrap().entity_id;
            let (id, payload) = sb::player_command(entity_id, if v { 3 } else { 4 }, 0);
            let _ = conn.write_packet(id, &payload);
        }
        Command::SetSneak(v) => {
            st.sneak = v;
            st.input.sneak = v;
            let entity_id = shared.state.read().unwrap().entity_id;
            let (id, payload) = sb::player_command(entity_id, if v { 0 } else { 1 }, 0);
            let _ = conn.write_packet(id, &payload);
        }
        Command::SetFlying(v) => {
            let (gamemode, can_fly) = {
                let mut state = shared.state.write().unwrap();
                state.flying = v;
                (state.gamemode, state.gamemode == 1 || state.gamemode == 3)
            };
            if can_fly {
                st.flying = v;
                // `Player Command` has no flying action in 1.20.1; flight is
                // toggled by re-sending our abilities with the flying bit.
                let (id, payload) = sb::player_abilities(v, true, gamemode == 1, 0.05);
                let _ = conn.write_packet(id, &payload);
            } else {
                st.flying = false;
            }
        }
        Command::CreativeSlot { slot, item, count } => {
            match build_creative_slot(item.trim_start_matches("minecraft:"), count) {
                Some(payload) => {
                    // inventory slots: hotbar is 36..=44
                    let inventory_slot = 36 + slot.clamp(0, 8) as i16;
                    let (id, payload2) = sb::set_creative_mode_slot(inventory_slot, &payload);
                    let _ = conn.write_packet(id, &payload2);
                }
                None => {
                    let _ = ev_tx.send(Event::Error(format!("unknown item {item}")));
                }
            }
        }
        Command::SetHeldSlot(slot) => {
            let (id, payload) = sb::set_held_item(slot as i16);
            let _ = conn.write_packet(id, &payload);
            shared.state.write().unwrap().held_slot = slot;
        }
        Command::ClickContainer {
            window_id,
            slot,
            button,
            mode,
        } => {
            // The server reconciles clicks against the state id it last sent,
            // and vanilla clients echo every slot the click may touch.  The
            // empty prediction list used to be fine on vanilla servers, but
            // ViaVersion (Knight's backends run 1.21.11 behind our 1.20.1)
            // fails to translate a click without one and kicks the client with
            // a DecoderException — so send our item view of the slot.
            //
            // Window 0 (the player inventory screen) works the same way, with
            // `inventory_state_id` as its revision counter and the tracked
            // cursor stack as the carried item.
            let (state_id, changed, carried) = {
                let state = shared.state.read().unwrap();
                let (state_id, slot_stack): (i32, Option<ItemStack>) = if window_id == 0 {
                    (
                        state.inventory_state_id,
                        usize::try_from(slot)
                            .ok()
                            .and_then(|i| state.inventory.get(i).copied()),
                    )
                } else {
                    match state.container.as_ref().filter(|c| c.window_id == window_id) {
                        Some(c) => (
                            c.state_id,
                            usize::try_from(slot)
                                .ok()
                                .and_then(|i| c.slots.get(i).copied()),
                        ),
                        None => (0, None),
                    }
                };
                let cursor = state.cursor_stack;
                let mut changed: Vec<(i16, i32, i8)> = Vec::new();
                let mut carried: Option<(i32, i8)> = None;
                if let Some(slot_stack) = slot_stack {
                    match mode {
                        // Predict the plain left/right pickup so the server
                        // (which stays authoritative and resends slots)
                        // sees the same outcome a vanilla client predicts.
                        ClickMode::Pickup if button == 0 => {
                            if cursor.is_empty() {
                                changed.push((slot, 0, 0));
                                if !slot_stack.is_empty() {
                                    carried = Some((slot_stack.item_id, slot_stack.count));
                                }
                            } else if slot_stack.is_empty() {
                                changed.push((slot, cursor.item_id, cursor.count));
                            } else if cursor.item_id == slot_stack.item_id {
                                let combined = cursor.count as i32 + slot_stack.count as i32;
                                let placed = combined.min(64) as i8;
                                changed.push((slot, slot_stack.item_id, placed));
                                if combined > 64 {
                                    carried = Some((cursor.item_id, (combined - 64) as i8));
                                }
                            } else {
                                // swap cursor and slot contents
                                changed.push((slot, cursor.item_id, cursor.count));
                                carried = Some((slot_stack.item_id, slot_stack.count));
                            }
                        }
                        _ => {
                            changed.push((slot, slot_stack.item_id, slot_stack.count));
                            if !cursor.is_empty() {
                                carried = Some((cursor.item_id, cursor.count));
                            }
                        }
                    }
                } else if !cursor.is_empty() {
                    carried = Some((cursor.item_id, cursor.count));
                }
                (state_id, changed, carried)
            };
            let (id, payload) = sb::click_container(
                window_id as i32,
                state_id,
                slot,
                button,
                mode.id(),
                &changed,
                carried,
            );
            let _ = conn.write_packet(id, &payload);
        }
        Command::CloseContainer => {
            let window_id = {
                let mut state = shared.state.write().unwrap();
                state.container.take().map(|c| c.window_id)
            };
            if let Some(window_id) = window_id {
                let (id, payload) = sb::close_container(window_id);
                let _ = conn.write_packet(id, &payload);
                let _ = ev_tx.send(Event::ContainerClosed { window_id });
            }
        }
        Command::Raw { id, payload } => {
            let _ = conn.write_packet(id, &payload);
        }
        Command::Ping => {
            let _ = ev_tx.send(Event::Snapshot(Box::new(shared.snapshot())));
        }
        Command::Disconnect => {
            conn.shutdown();
            return false;
        }
    }
    true
}

/// Reach for hitting an entity, measured on the horizontal plane.
const REACH_ENTITY: f64 = 2.6;
/// Reach for right-clicking a block (survival default is 4.5).
const REACH_BLOCK: f64 = 4.5;
/// 1.6 attacks per second for most weapons, at 20 ticks per second.
const ATTACK_COOLDOWN_TICKS: u32 = 12;
/// Ticks without making 0.3 blocks of progress before we give up.
const STUCK_TICKS: u32 = 60;

fn set_notice(shared: &BotShared, text: impl Into<String>) {
    let mut s = shared.state.write().unwrap();
    s.notice = text.into();
    s.notice_seq += 1;
}

fn clear_order(shared: &BotShared, st: &mut LoopState) {
    st.task = None;
    st.path.clear();
    let mut s = shared.state.write().unwrap();
    s.task.clear();
    s.task_detail.clear();
}

fn finish_order(shared: &BotShared, st: &mut LoopState, notice: &str) -> Input {
    clear_order(shared, st);
    set_notice(shared, notice);
    Input::default()
}

/// Turn the active click order into movement input for this tick, and
/// perform the action (swing, right-click) once the bot is within reach.
fn drive_task(shared: &Arc<BotShared>, conn: &mut Connection, st: &mut LoopState) -> Input {
    let Some(task) = st.task else {
        return Input::default();
    };
    let (pos, on_ground) = {
        let s = shared.state.read().unwrap();
        (s.position, s.on_ground)
    };
    let eye = Vec3::new(pos.x, pos.y + 1.62, pos.z);
    let feet = pos.block();
    st.attack_cd = st.attack_cd.saturating_sub(1);

    // Where we are heading, how to recognise a good stopping cell, and how
    // often to recompute the route (moving entities need it, fixed blocks don't).
    let target: (f64, f64, f64);
    let goal: Box<dyn Fn(Cell) -> bool>;
    let repath_every: u32;
    match task {
        Task::MoveTo { x, y, z } => {
            let on_cell = pos.horizontal_distance_to(Vec3::new(x as f64 + 0.5, pos.y, z as f64 + 0.5)) < 0.3
                && (pos.y - y as f64).abs() < 0.6;
            if on_cell {
                return finish_order(shared, st, "arrived");
            }
            target = (x as f64 + 0.5, y as f64, z as f64 + 0.5);
            goal = Box::new(move |c| c == (x, y, z));
            repath_every = 0;
        }
        Task::Attack { entity_id } => {
            let entity = shared.entities.read().unwrap().get(&entity_id).map(|e| e.position);
            let Some(ep) = entity else {
                return finish_order(shared, st, "target is gone");
            };
            let in_reach = pos.horizontal_distance_to(ep) <= REACH_ENTITY && (pos.y - ep.y).abs() < 1.5;
            if in_reach {
                // stop walking and face the target, then swing when ready
                let centre = Vec3::new(ep.x, ep.y + 0.9, ep.z);
                let yaw = physics::yaw_to(eye, centre);
                let pitch = physics::pitch_to(eye, centre);
                st.stuck_anchor = pos;
                st.stuck_ticks = 0;
                if st.attack_cd == 0 {
                    let (id, payload) = sb::interact(entity_id, 1, None, 0);
                    let _ = conn.write_packet(id, &payload);
                    let (id, payload) = sb::swing_arm(0);
                    let _ = conn.write_packet(id, &payload);
                    st.attack_cd = ATTACK_COOLDOWN_TICKS;
                }
                return Input {
                    yaw: Some(yaw),
                    pitch: Some(pitch),
                    ..Input::default()
                };
            }
            target = (ep.x, ep.y, ep.z);
            goal = Box::new(move |c| {
                let dx = c.0 as f64 + 0.5 - ep.x;
                let dz = c.2 as f64 + 0.5 - ep.z;
                (dx * dx + dz * dz).sqrt() <= REACH_ENTITY - 0.4 && (c.1 as f64 - ep.y).abs() < 1.5
            });
            repath_every = 10;
        }
        Task::Use { x, y, z } => {
            let block = Vec3::new(x as f64 + 0.5, y as f64 + 0.5, z as f64 + 0.5);
            if eye.distance_to(block) <= REACH_BLOCK {
                // right-click the face that points at us
                let dx = pos.x - block.x;
                let dz = pos.z - block.z;
                let face: i32 = if eye.y > block.y + 0.5 {
                    1 // top
                } else if dx.abs() > dz.abs() {
                    if dx > 0.0 { 5 } else { 4 } // east / west
                } else if dz > 0.0 {
                    3 // south
                } else {
                    2 // north
                };
                st.sequence += 1;
                let (id, payload) = sb::use_item_on(0, x, y, z, face, (0.5, 0.5, 0.5), false, st.sequence);
                let _ = conn.write_packet(id, &payload);
                let (id, payload) = sb::swing_arm(0);
                let _ = conn.write_packet(id, &payload);
                return finish_order(shared, st, "used block");
            }
            target = (block.x, block.y, block.z);
            goal = Box::new(move |c| {
                Vec3::new(c.0 as f64 + 0.5, c.1 as f64 + 1.62, c.2 as f64 + 0.5).distance_to(block) <= REACH_BLOCK - 0.5
            });
            repath_every = 10;
        }
    }

    // (re)compute the route when we have none, or it is time to refresh it
    st.repath_in = st.repath_in.saturating_sub(1);
    if st.path.is_empty() || (repath_every > 0 && st.repath_in == 0) {
        let found = {
            let world = shared.world.read().unwrap();
            path::find_path(&world, feet, target, &*goal, 6000)
        };
        match found {
            Some(cells) => {
                st.path = cells.into();
                st.repath_in = if repath_every > 0 { repath_every } else { u32::MAX };
            }
            None => {
                if st.path.is_empty() {
                    return finish_order(shared, st, "no path there");
                }
            }
        }
    }

    // stuck detection: no real progress for a while means give up
    if pos.horizontal_distance_to(st.stuck_anchor) > 0.3 {
        st.stuck_anchor = pos;
        st.stuck_ticks = 0;
    } else {
        st.stuck_ticks += 1;
        if st.stuck_ticks == 20 {
            // try a fresh route once before giving up
            st.path.clear();
        }
        if st.stuck_ticks >= STUCK_TICKS {
            return finish_order(shared, st, "stuck, order cancelled");
        }
    }

    // drop waypoints we are already standing on
    while let Some(&(nx, _, nz)) = st.path.front() {
        let here = Vec3::new(nx as f64 + 0.5, pos.y, nz as f64 + 0.5);
        if pos.horizontal_distance_to(here) < 0.25 {
            st.path.pop_front();
        } else {
            break;
        }
    }

    match st.path.front() {
        Some(&(nx, ny, nz)) => {
            let next = Vec3::new(nx as f64 + 0.5, pos.y, nz as f64 + 0.5);
            Input {
                forward: 1.0,
                yaw: Some(physics::yaw_to(pos, next)),
                // climbing a block: jump as soon as we are on the ground
                jump: ny > feet.1 && on_ground,
                ..Input::default()
            }
        }
        None => Input::default(),
    }
}

/// Build the `Slot` payload for a creative mode inventory write:
/// `present bool, item id VarInt, count i8, nbt (TAG_End)`.
fn build_creative_slot(item: &str, count: i8) -> Option<Vec<u8>> {
    let item_id = Registries::get().item_id(item)?;
    let mut w = menace_protocol::Writer::new();
    w.bool(true).varint(item_id).i8(count).u8(0);
    Some(w.into_inner())
}

/// `Set Container Content` for window 0: pad the server's slot list out to
/// the standard 46 player inventory slots (older or lazy servers may send
/// fewer).
fn full_player_inventory(slots: &[(i32, i8)]) -> Vec<ItemStack> {
    let mut out = vec![ItemStack::default(); PLAYER_INVENTORY_SLOTS];
    for (i, &(item_id, count)) in slots.iter().take(PLAYER_INVENTORY_SLOTS).enumerate() {
        out[i] = ItemStack { item_id, count };
    }
    out
}

// ---------------------------------------------------------------------------
// packet handling
// ---------------------------------------------------------------------------

fn handle_packet(
    shared: &Arc<BotShared>,
    packet: Packet,
    conn: &mut Connection,
    ev_tx: &Sender<Event>,
) -> Result<(), BotError> {
    match packet {
        Packet::JoinGame(game) => {
            // was the client already playing?  then this JoinGame is a proxy
            // server-switch, and a vanilla client re-announces itself: fresh
            // client settings plus the brand plugin message.  Backends whose
            // plugins wait for those kick silent clients.
            let mid_play = shared.state.read().unwrap().has_position;
            let view_distance = game.view_distance;
            let dimension = game.dimension();
            println!(
                "[join] dimension {:?}: min_y {} height {} (world {}..{})",
                dimension.name,
                dimension.min_y,
                dimension.height,
                dimension.min_y,
                dimension.min_y + dimension.height
            );
            let mut world = shared.world.write().unwrap();
            world.min_y = dimension.min_y;
            world.height = dimension.height;
            world.name = game.dimension_name.clone();
            world.clear();
            let mut state = shared.state.write().unwrap();
            state.entity_id = game.entity_id;
            state.gamemode = game.gamemode;
            state.dimension = game.dimension_name.clone();
            state.dimension_type = game.dimension_type.clone();
            state.view_distance = game.view_distance;
            // Creative does not mean "flying": the server decides, and it tells
            // us in `Player Abilities`.  Assuming flight here made the client
            // fly at 4.4 m/s while the server still had us walking, so every
            // tick got corrected and the player could not move at all.
            state.flying = false;
            drop(state);
            shared.awaiting_sync.store(true, Ordering::SeqCst);
            if mid_play {
                let info = sb::ClientInformation {
                    view_distance: view_distance.clamp(2, 32) as i8,
                    ..Default::default()
                };
                let (sid, sp) = sb::client_information(&info);
                let _ = conn.write_packet(sid, &sp);
                let mut brand = Vec::with_capacity(16);
                let tag = b"vanilla";
                brand.push(tag.len() as u8);
                brand.extend_from_slice(tag);
                let (bid, bp) = sb::plugin_message("minecraft:brand", &brand);
                let _ = conn.write_packet(bid, &bp);
            }
        }
        Packet::ChunkData(chunk) => {
            let (cx, cz) = (chunk.x, chunk.z);
            shared.world.write().unwrap().insert_chunk(&chunk);
            shared.mark_chunk_dirty(cx, cz);
            let _ = ev_tx.send(Event::ChunkLoaded { x: cx, z: cz });
        }
        Packet::UnloadChunk { x, z } => {
            shared.world.write().unwrap().unload_chunk(x, z);
            // No block change: the chunk-unload binary message already removes
            // every block the browser knows about, so an extra edit would only
            // fabricate a phantom change at (x << 4, 0, z << 4).
            shared.mark_chunk_dirty(x, z);
            let _ = ev_tx.send(Event::ChunkUnloaded { x, z });
        }
        Packet::BlockUpdate { x, y, z, state } => {
            shared.world.write().unwrap().set_block(x, y, z, state);
            shared.mark_chunk_dirty(x >> 4, z >> 4);
            shared
                .block_changes
                .lock()
                .unwrap()
                .push(BlockChange { x, y, z, state });
            let _ = ev_tx.send(Event::BlockChanged(BlockChange { x, y, z, state }));
        }
        Packet::SectionBlocks { updates, .. } => {
            {
                let mut world = shared.world.write().unwrap();
                for (x, y, z, state) in &updates {
                    world.set_block(*x, *y, *z, *state);
                }
            }
            let mut changes = shared.block_changes.lock().unwrap();
            for (x, y, z, state) in updates {
                shared.mark_chunk_dirty(x >> 4, z >> 4);
                changes.push(BlockChange { x, y, z, state });
                let _ = ev_tx.send(Event::BlockChanged(BlockChange { x, y, z, state }));
            }
        }
        Packet::PlayerPosition {
            x,
            y,
            z,
            yaw,
            pitch,
            flags,
            teleport_id,
            ..
        } => {
            if std::env::var_os("MENACE_TRACE").is_some() {
                let (cur, has) = {
                    let st = shared.state.read().unwrap();
                    (st.position, st.has_position)
                };
                eprintln!(
                    "[syncpos] flags=0x{flags:02X} -> ({x:.3}, {y:.3}, {z:.3}) yaw={yaw:.2} pitch={pitch:.2} tid={teleport_id} (cur {cur:?} has={has})"
                );
            }
            {
                let mut state = shared.state.write().unwrap();
                // Bits 0..2 are relative X/Y/Z, bits 3 and 4 relative yaw and
                // pitch.  A relative teleport before we have a position is
                // treated as absolute; that cannot happen with vanilla.
                let (nx, ny, nz) = if state.has_position {
                    (
                        if flags & 0x01 != 0 { state.position.x + x } else { x },
                        if flags & 0x02 != 0 { state.position.y + y } else { y },
                        if flags & 0x04 != 0 { state.position.z + z } else { z },
                    )
                } else {
                    (x, y, z)
                };
                state.position = Vec3::new(nx, ny, nz);
                state.velocity = Vec3::default();
                state.yaw = if flags & 0x08 != 0 {
                    (state.yaw + yaw).rem_euclid(360.0)
                } else {
                    yaw.rem_euclid(360.0)
                };
                state.pitch = if flags & 0x10 != 0 {
                    (state.pitch + pitch).clamp(-90.0, 90.0)
                } else {
                    pitch
                };
                // The flags byte in Synchronize Player Position encodes which
                // fields are *relative* (bits 0–4 for x/y/z/yaw/pitch). It does
                // NOT carry an on-ground flag — that was a misreading of the
                // protocol.  Resetting velocity on teleport is correct.
                state.has_position = true;
            }
            // Recompute on_ground at the *new* spot before announcing it:
            // the value still in state is the pre-teleport one, and
            // echoing e.g. `true` for a correction into mid-air (or
            // `false` for one onto solid ground) is one more disagreement
            // for the server to correct back.
            {
                let (pos, flying) = {
                    let s = shared.state.read().unwrap();
                    (s.position, s.flying)
                };
                let on_ground = !flying && {
                    let world = shared.world.read().unwrap();
                    let half = physics::PLAYER_WIDTH / 2.0;
                    world.box_collides(
                        (pos.x - half, pos.y - 0.05, pos.z - half),
                        (pos.x + half, pos.y, pos.z + half),
                    )
                };
                shared.state.write().unwrap().on_ground = on_ground;
            }
            shared.awaiting_sync.store(false, Ordering::SeqCst);
            let (id, payload) = sb::confirm_teleportation(teleport_id);
            let _ = conn.write_packet(id, &payload);
            if std::env::var_os("MENACE_TELEPORT_ANNOUNCE").is_none() {
                return Ok(());
            }
            // Optional instant position announcement after a teleport.
            // DEFAULT OFF: vanilla clients do not do this (their next
            // tick's movement packet covers it), and on the Knight
            // backend (Velocity + ViaVersion + Grim) the duplicate
            // position+rotation packet right after the confirm broke
            // Grim's input derivation — after the first teleport its
            // prediction froze and every later step was pinned back
            // (verified live, A/B).  Kept behind MENACE_TELEPORT_ANNOUNCE=1
            // for diagnosis only.
            let (px, py, pz, yaw, pitch, on_ground) = {
                let s = shared.state.read().unwrap();
                (s.position.x, s.position.y, s.position.z, s.yaw, s.pitch, s.on_ground)
            };
            let (id, payload) = sb::set_player_position_rotation(px, py, pz, yaw, pitch, on_ground);
            let _ = conn.write_packet(id, &payload);
        }
        Packet::SetHealth {
            health,
            food,
            saturation,
        } => {
            let (died, was_alive) = {
                let mut state = shared.state.write().unwrap();
                let was_alive = state.alive;
                state.health = health;
                state.food = food;
                state.saturation = saturation;
                state.alive = health > 0.0;
                (health <= 0.0, was_alive)
            };
            let _ = ev_tx.send(Event::HealthChanged { health, food });
            if died && was_alive {
                let _ = ev_tx.send(Event::Died { message: None });
            } else if !died && !was_alive {
                let _ = ev_tx.send(Event::Respawned);
            }
        }
        Packet::Abilities { flags, .. } => {
            // The server is authoritative about flight; `LoopState` picks the
            // new value up on the next tick (see `tick_once`).
            // Bit 3 (0x08) indicates creative mode; keep the gamemode in sync
            // so the web client and breaking logic see the correct value even
            // if Game Event 3 was not sent.
            let mut state = shared.state.write().unwrap();
            state.flying = flags & 0x02 != 0;
            if flags & 0x08 != 0 && state.gamemode != 1 {
                state.gamemode = 1;
            } else if flags & 0x08 == 0 && state.gamemode == 1 {
                // The server removed creative mode; fall back to survival
                // unless we know we are in spectator (which also has bit 3
                // clear, but that case is handled by Game Event 3).
                state.gamemode = 0;
            }
        }
        Packet::SetExperience { level, .. } => {
            shared.state.write().unwrap().xp_level = level;
        }
        Packet::SetHeldItem(slot) => {
            shared.state.write().unwrap().held_slot = slot;
        }
        Packet::SetEquipment { entity_id, slots } => {
            let mut entities = shared.entities.write().unwrap();
            if let Some(entity) = entities.get_mut(&entity_id) {
                for (slot, item_id, count) in slots {
                    // Equipment slot ids: 2=boots, 3=leggings, 4=chestplate, 5=helmet.
                    if (2..=5).contains(&slot) {
                        entity.armor[(slot - 2) as usize] = if count > 0 { item_id } else { 0 };
                    }
                }
            }
        }
        Packet::OpenScreen { window_id, menu_type, title } => {
            // container titles are translation keys such as "container.chest";
            // custom names arrive as plain text already
            let title = title.trim_start_matches("container.").replace('_', " ");
            if window_id != 0 {
                // window 0 is the player's own inventory: never a container
                let container = Container {
                    window_id,
                    menu_type,
                    title: title.clone(),
                    state_id: 0,
                    slots: Vec::new(),
                };
                let _ = ev_tx.send(Event::ContainerOpened {
                    window_id,
                    menu_type,
                    title: title.clone(),
                });
                shared.state.write().unwrap().container = Some(container);
                set_notice(shared, format!("opened {title}"));
            } else {
                shared.state.write().unwrap().container = None;
            }
        }
        Packet::WindowItems { window_id, state_id, slots, carried } => {
            // window 0 is the player's inventory: hotbar is slots 36..=44
            if window_id == 0 {
                let mut state = shared.state.write().unwrap();
                state.inventory_state_id = state_id;
                state.cursor_stack = ItemStack { item_id: carried.0, count: carried.1 };
                state.inventory = full_player_inventory(&slots);
                for (i, &(item_id, count)) in slots.iter().skip(36).take(9).enumerate() {
                    state.hotbar[i] = ItemStack { item_id, count };
                }
                if let Some(container) = state.container.as_mut() {
                    if container.window_id == 0 {
                        container.slots.clear();
                    }
                }
            } else {
                let mut state = shared.state.write().unwrap();
                state.cursor_stack = ItemStack { item_id: carried.0, count: carried.1 };
                if let Some(container) = state.container.as_mut() {
                    if container.window_id == window_id {
                        container.slots = slots
                            .iter()
                            .map(|&(item_id, count)| ItemStack { item_id, count })
                            .collect();
                        // only a real revision advances the counter
                        if state_id != 0 {
                            container.state_id = state_id;
                        }
                        let _ = ev_tx.send(Event::ContainerUpdated { window_id });
                    }
                }
            }
        }
        Packet::SetContainerSlot {
            window_id,
            state_id,
            slot,
            item_id,
            count,
        } => {
            let stack = ItemStack { item_id, count };
            let mut state = shared.state.write().unwrap();
            if slot < 0 {
                // slot -1 is the cursor stack: remember what is being
                // carried (and the window revision it arrived with).
                state.cursor_stack = stack;
                if window_id == 0 {
                    state.inventory_state_id = state_id;
                } else if let Some(container) = state.container.as_mut() {
                    if container.window_id == window_id && state_id != 0 {
                        container.state_id = state_id;
                    }
                }
                return Ok(());
            }
            if window_id == 0 {
                state.inventory_state_id = state_id;
                let index = slot as usize;
                if index < state.inventory.len() {
                    state.inventory[index] = stack;
                }
                if (36..=44).contains(&slot) {
                    let index = (slot - 36) as usize;
                    state.hotbar[index] = stack;
                    let _ = ev_tx.send(Event::HotbarChanged {
                        slot: index as i8,
                        item: stack,
                    });
                }
            } else if let Some(container) = state.container.as_mut() {
                if container.window_id == window_id {
                    // grow defensively: the slot list may trail the edits
                    let index = slot as usize;
                    if index >= container.slots.len() {
                        container.slots.resize(
                            index + 1,
                            ItemStack::default(),
                        );
                    }
                    container.slots[index] = stack;
                    // only a real revision advances the counter
                    if state_id != 0 {
                        container.state_id = state_id;
                    }
                    let _ = ev_tx.send(Event::ContainerSlotChanged {
                        window_id,
                        slot,
                        item: stack,
                    });
                }
            }
        }
        Packet::SetCenterChunk { .. } => {}
        Packet::SetRenderDistance(distance) => {
            shared.state.write().unwrap().view_distance = distance;
        }
        Packet::SetDefaultSpawn { x, y, z, .. } => {
            shared.state.write().unwrap().spawn =
                Some(Vec3::new(x as f64, y as f64, z as f64));
        }
        Packet::GameEvent { event, value } => {
            // Game event 3 = "Change game mode": the value is the new gamemode
            // as an integer (0=survival, 1=creative, 2=adventure, 3=spectator).
            // Without handling this, a server that changes the gamemode after
            // login (e.g. lobby → survival) would leave the bot stuck in the
            // initial mode, breaking digging timers and creative-only actions.
            if event == 3 {
                shared.state.write().unwrap().gamemode = value as u8;
            }
            // Weather events
            let mut state = shared.state.write().unwrap();
            match event {
                1 => state.raining = true,
                2 => state.raining = false,
                7 => state.rain_level = value,
                8 => state.thunder_level = value,
                _ => {}
            }
            // Thundering is when both rain and thunder level are high
            state.thundering = state.raining && state.thunder_level > 0.0;
        }
        Packet::UpdateTime {
            world_age,
            time_of_day,
        } => {
            let mut st = shared.state.write().unwrap();
            st.world_time = time_of_day;
            st.world_age = world_age;
            drop(st);
            let _ = ev_tx.send(Event::WorldTime {
                age: world_age,
                time: time_of_day,
            });
        }
        Packet::Chat(message) => {
            let seq = shared.chat_seq.fetch_add(1, Ordering::SeqCst);
            // Resolve the sender uuid through the tab list so the browser can
            // show `<name> text` instead of a bare uuid.
            let sender_name = message.sender.and_then(|uuid| {
                let players = shared.players.read().unwrap();
                players
                    .get(&uuid)
                    .map(|p| p.name.clone())
                    .filter(|name| !name.is_empty())
            });
            let entry = ChatEntry {
                seq,
                plain: message.plain,
                raw_json: message.raw_json,
                sender: message.sender,
                sender_name,
                overlay: message.overlay,
            };
            {
                let mut log = shared.chat.write().unwrap();
                log.push_back(entry.clone());
                while log.len() > 500 {
                    log.pop_front();
                }
            }
            let _ = ev_tx.send(Event::Chat(entry));
        }
        Packet::PlayerInfoUpdate(update) => {
            if std::env::var_os("MENACE_TRACE").is_some() {
                eprintln!("[play] player info: {} entries", update.entries.len());
            }
            let mut new_players = Vec::new();
            let mut players = shared.players.write().unwrap();
            for entry in update.entries {
                let is_new = !players.contains_key(&entry.uuid);
                let info = players.entry(entry.uuid).or_insert_with(|| PlayerInfo {
                    uuid: entry.uuid,
                    ..Default::default()
                });
                if let Some(name) = entry.name {
                    info.name = name;
                }
                if let Some(gm) = entry.gamemode {
                    info.gamemode = gm;
                }
                if let Some(latency) = entry.latency {
                    info.latency = latency;
                }
                if entry.display_name.is_some() {
                    info.display_name = entry.display_name;
                }
                if let Some(listed) = entry.listed {
                    info.listed = listed;
                }
                if is_new && !info.name.is_empty() {
                    new_players.push(info.clone());
                }
            }
            drop(players);
            for info in new_players {
                let _ = ev_tx.send(Event::PlayerJoined(info));
            }
        }
        Packet::PlayerInfoRemove(uuids) => {
            let mut players = shared.players.write().unwrap();
            for uuid in uuids {
                players.remove(&uuid);
                let _ = ev_tx.send(Event::PlayerLeft(uuid));
            }
        }
        Packet::SpawnEntity(spawn) => {
            trace_ids("spawn", &[spawn.entity_id]);
            let mut entity = Entity::new(spawn.entity_id);
            entity.uuid = Some(spawn.uuid);
            entity.kind = spawn.kind;
            entity.kind_name = Registries::get()
                .entity_type_name(spawn.kind)
                .unwrap_or("unknown")
                .to_string();
            entity.position = Vec3::new(spawn.x, spawn.y, spawn.z);
            entity.yaw = spawn.yaw;
            entity.pitch = spawn.pitch;
            entity.head_yaw = spawn.head_yaw;
            entity.velocity = Vec3::new(
                spawn.velocity.0 as f64 / 8000.0,
                spawn.velocity.1 as f64 / 8000.0,
                spawn.velocity.2 as f64 / 8000.0,
            );
            shared.entities.write().unwrap().insert(entity.id, entity);
        }
        Packet::SpawnPlayer(spawn) => {
            let mut entity = Entity::new(spawn.entity_id);
            entity.uuid = Some(spawn.uuid);
            entity.kind_name = "player".into();
            entity.kind = Registries::get().entity_type_id("player").unwrap_or(-1);
            entity.position = Vec3::new(spawn.x, spawn.y, spawn.z);
            entity.yaw = spawn.yaw;
            entity.pitch = spawn.pitch;
            entity.is_player = true;
            shared.entities.write().unwrap().insert(entity.id, entity);
        }
        Packet::EntityPosition {
            entity_id,
            dx,
            dy,
            dz,
            yaw,
            pitch,
            on_ground,
        } => {
            let mut entities = shared.entities.write().unwrap();
            if let Some(e) = entities.get_mut(&entity_id) {
                e.position.x += dx as f64 / 4096.0;
                e.position.y += dy as f64 / 4096.0;
                e.position.z += dz as f64 / 4096.0;
                if let Some(yaw) = yaw {
                    e.yaw = yaw;
                }
                if let Some(pitch) = pitch {
                    e.pitch = pitch;
                }
                e.on_ground = on_ground;
            }
        }
        Packet::TeleportEntity {
            entity_id,
            x,
            y,
            z,
            yaw,
            pitch,
            on_ground,
        } => {
            let mut entities = shared.entities.write().unwrap();
            if let Some(e) = entities.get_mut(&entity_id) {
                e.position = Vec3::new(x, y, z);
                e.yaw = yaw;
                e.pitch = pitch;
                e.on_ground = on_ground;
            }
        }
        Packet::EntityVelocity { entity_id, velocity } => {
            let mut entities = shared.entities.write().unwrap();
            if let Some(e) = entities.get_mut(&entity_id) {
                e.velocity = Vec3::new(
                    velocity.0 as f64 / 8000.0,
                    velocity.1 as f64 / 8000.0,
                    velocity.2 as f64 / 8000.0,
                );
            }
        }
        Packet::RemoveEntities(ids) => {
            trace_ids("remove", &ids);
            let mut entities = shared.entities.write().unwrap();
            for id in ids {
                entities.remove(&id);
            }
        }
        Packet::SetHeadRotation { entity_id, head_yaw } => {
            // Entities rotate their body (yaw) and head (head_yaw) independently.
            // Without this packet, mobs appear to have no neck — they stare
            // straight ahead instead of looking at the player they're targeting.
            let mut entities = shared.entities.write().unwrap();
            if let Some(e) = entities.get_mut(&entity_id) {
                e.head_yaw = head_yaw;
            }
        }
        Packet::EntityEvent { entity_id, status } => {
            // Status 3 = entity death, 2 = hurt, 46 = iron golem crack, etc.
            // We don't render animations yet, but consuming the packet keeps
            // the parser in sync with the stream.
            let _ = (entity_id, status);
        }
        Packet::ChangeDifficulty { difficulty, locked } => {
            // 0=peaceful, 1=easy, 2=normal, 3=hard.  We don't change gameplay
            // based on difficulty, but store it in case the web UI wants it.
            let _ = (difficulty, locked);
        }
        Packet::Explosion { x, y, z, velocity: _, records: _ } => {
            // The server already applied explosion knockback to our velocity.
            let _ = (x, y, z);
        }
        Packet::SetEntityMetadata { entity_id: _, _bytes } => {
            // Metadata is baroque and entity-type-specific.  We don't render
            // nametags or entity-held items yet, so just consume and discard.
            let _ = _bytes;
        }
        Packet::ChunkBiomes { _bytes } => {
            // We don't render biomes yet.  Consume the packet to stay in sync.
            let _ = _bytes;
        }
        Packet::PickupItem { collected_id, collector_id: _, amount: _ } => {
            // An item was picked up.  Remove it from the entity list.
            let mut entities = shared.entities.write().unwrap();
            entities.remove(&collected_id);
        }
        Packet::EntityAnimation { entity_id, animation } => {
            // Animation IDs: 0=swing main hand, 1=take damage, 2=leave bed,
            // 3=swing offhand, 4=critical hit, 5=magic critical hit
            let mut entities = shared.entities.write().unwrap();
            if let Some(entity) = entities.get_mut(&entity_id) {
                // Store animation state for rendering (future enhancement)
                let _ = (animation, entity);
            }
        }
        Packet::SetBlockDestroyStage { entity_id, x, y, z, stage } => {
            // Show crack overlay on blocks being broken by entities
            // Stage 0-9 where 9 is about to break
            let mut state = shared.state.write().unwrap();
            if stage == 255 {
                // Special value means "stop breaking"
                state.breaking_block = None;
            } else {
                state.breaking_block = Some((x, y, z, stage));
            }
            let _ = entity_id;
        }
        Packet::WorldEvent { event_id, x, y, z, data, disable_relative_volume } => {
            // Event IDs: 1000=dispenser dispenses, 1001=dispenser fail,
            // 1015-1022=ghast sounds, 2000-2009=particle effects, etc.
            // We don't render these yet but could track them for future use
            let _ = (event_id, x, y, z, data, disable_relative_volume);
        }
        Packet::EntitySoundEffect { sound_id, sound_category, entity_id, volume, pitch } => {
            // Sound plays at an entity's location
            let _ = (sound_id, sound_category, entity_id, volume, pitch);
        }
        Packet::SoundEffect { sound_id, sound_category, x, y, z, volume, pitch } => {
            // Sound plays at fixed coordinates (x,y,z are fixed-point i32)
            let _ = (sound_id, sound_category, x, y, z, volume, pitch);
        }
        Packet::Respawn {
            dimension_type,
            dimension_name,
            gamemode,
            ..
        } => {
            let closed = {
                let mut state = shared.state.write().unwrap();
                state.dimension = dimension_name;
                state.dimension_type = dimension_type;
                state.gamemode = gamemode;
                state.alive = true;
                state.health = 20.0;
                // any open container died with the previous world
                state.container.take().map(|c| c.window_id)
            };
            if let Some(window_id) = closed {
                let _ = ev_tx.send(Event::ContainerClosed { window_id });
            }
            shared.world.write().unwrap().clear();
            shared.entities.write().unwrap().clear();
        }
        Packet::FeatureFlags(flags) => {
            *shared.feature_flags.write().unwrap() = flags;
        }
        Packet::Ping(id) => {
            // The server pings us to measure the round trip; echo it back
            // the way vanilla does, otherwise it kicks the client as unresponsive.
            let (pid, payload) = sb::pong(id);
            let _ = conn.write_packet(pid, &payload);
        }
        Packet::CloseContainer(window_id) => {
            // the server confirms our Close Container (or closes one itself);
            // only retire the container we are actually tracking
            let matches = {
                let state = shared.state.read().unwrap();
                state
                    .container
                    .as_ref()
                    .map(|c| c.window_id == window_id)
                    .unwrap_or(false)
            };
            if matches {
                shared.state.write().unwrap().container = None;
                let _ = ev_tx.send(Event::ContainerClosed { window_id });
            }
        }
        Packet::ResourcePack { uuid, .. } => {
            // Default (`ignore`): send nothing — see the note on the
            // `RESOURCE_PACK_*` constants.  The other modes exist for
            // servers that stall without an answer.
            match pack_mode().as_str() {
                "ignore" => {}
                "decline" => {
                    let (id, payload) = sb::resource_pack_response(uuid, RESOURCE_PACK_DECLINED);
                    let _ = conn.write_packet(id, &payload);
                }
                "loaded" => {
                    let (id, payload) = sb::resource_pack_response(uuid, RESOURCE_PACK_LOADED);
                    let _ = conn.write_packet(id, &payload);
                }
                "acceptloaded" => {
                    let (id, payload) = sb::resource_pack_response(uuid, RESOURCE_PACK_ACCEPTED);
                    let _ = conn.write_packet(id, &payload);
                    let (id, payload) = sb::resource_pack_response(uuid, RESOURCE_PACK_LOADED);
                    let _ = conn.write_packet(id, &payload);
                }
                _ => {
                    let (id, payload) = sb::resource_pack_response(uuid, RESOURCE_PACK_ACCEPTED);
                    let _ = conn.write_packet(id, &payload);
                    *shared.pack_pending.lock().unwrap() =
                        Some((uuid, Instant::now() + pack_delay()));
                }
            }
        }
        Packet::UpdateAttributes { entity_id, attributes } => {
            let self_id = shared.state.read().unwrap().entity_id;
            if entity_id == self_id {
                let mut state = shared.state.write().unwrap();
                for attr in &attributes {
                    let v = attr.effective();
                    if attr.key.ends_with("movement_speed") {
                        state.movement_speed = v;
                    } else if attr.key.ends_with("flying_speed") {
                        state.flying_speed = v;
                    }
                }
                if std::env::var_os("MENACE_TRACE").is_some() {
                    let list: Vec<String> = attributes
                        .iter()
                        .map(|a| format!("{}={:.4}({:?})", a.key, a.effective(), a.modifiers.len()))
                        .collect();
                    eprintln!("[attrs] self {}: {}", entity_id, list.join(", "));
                }
            }
        }
        Packet::PluginMessage { channel, data } => {
            if std::env::var_os("MENACE_TRACE").is_some() {
                eprintln!("[plugin] {channel} ({} bytes)", data.len());
            }
        }
        | Packet::BundleDelimiter
        | Packet::Acknowledgement(_)
        | Packet::ServerData { .. }
        | Packet::KeepAlive(_)
        | Packet::Disconnect { .. }
        | Packet::EncryptionRequest { .. }
        | Packet::LoginSuccess { .. }
        | Packet::SetCompression { .. }
        | Packet::LoginPluginRequest { .. }
        | Packet::DisconnectLogin { .. }
        | Packet::Unknown { .. } => {}
    }
    Ok(())
}

fn trace_ids(what: &str, ids: &[i32]) {
    if std::env::var_os("MENACE_TRACE").is_some() {
        eprintln!("[entity] {what} {ids:?}");
    }
}

fn trace_packet(state: &str, id: i32, len: usize) {
    if std::env::var_os("MENACE_TRACE").is_some() {
        eprintln!("[{state}] <- 0x{id:02X} ({len} bytes)");
    }
}

struct ResolvedAddr<'a>(&'a str);

impl<'a> std::net::ToSocketAddrs for ResolvedAddr<'a> {
    type Iter = std::vec::IntoIter<std::net::SocketAddr>;
    fn to_socket_addrs(&self) -> std::io::Result<Self::Iter> {
        let (host, port) = split_addr(self.0);
        std::net::ToSocketAddrs::to_socket_addrs(&(host.as_str(), port))
    }
}

pub fn split_addr(addr: &str) -> (String, u16) {
    match addr.rsplit_once(':') {
        Some((host, port)) => match port.parse() {
            Ok(port) => (host.to_string(), port),
            Err(_) => (addr.to_string(), 25565),
        },
        None => (addr.to_string(), 25565),
    }
}

/// Convenience: ping a server without logging in.
pub fn ping(address: &str, protocol: ProtocolVersion) -> Result<StatusResponse, BotError> {
    Ok(menace_protocol::status::ping(address, protocol)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_splitting() {
        assert_eq!(split_addr("localhost:25565"), ("localhost".into(), 25565));
        assert_eq!(split_addr("example.com"), ("example.com".into(), 25565));
        assert_eq!(split_addr("1.2.3.4:1234"), ("1.2.3.4".into(), 1234));
    }

    #[test]
    fn creative_slot_payload() {
        let bytes = build_creative_slot("stone", 64).expect("stone is an item");
        let mut r = menace_protocol::Reader::new(&bytes);
        assert!(r.bool().unwrap());
        assert_eq!(r.varint().unwrap(), 1); // stone
        assert_eq!(r.i8().unwrap(), 64);
        assert_eq!(r.u8().unwrap(), 0); // TAG_End
        assert!(build_creative_slot("not_a_real_item", 1).is_none());
    }

    /// A `Connection` wired to a real socket pair so `handle_packet` /
    /// `handle_command` can be driven without a server.
    fn socket_pair() -> (Connection, std::net::TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let conn = Connection::connect(addr, Duration::from_secs(2)).unwrap();
        let (stream, _) = listener.accept().unwrap();
        (conn, stream)
    }

    fn loop_state(shared: &Arc<BotShared>) -> LoopState {
        LoopState {
            goto: None,
            input: Input::default(),
            sprint: false,
            sneak: false,
            flying: shared.state.read().unwrap().flying,
            sequence: 0,
            last_move_sent: None,
            last_input_flags: None,
            ticks_since_posrot: 0,
            ticks_since_send: 0,
            digging: None,
            task: None,
            path: VecDeque::new(),
            repath_in: 0,
            attack_cd: 0,
            stuck_anchor: Vec3::default(),
            stuck_ticks: 0,
            tick_events: false,
            auto_respawn: false,
            respawn_at: None,
        }
    }

    #[test]
    fn container_open_fill_and_close() {
        let shared = BotShared::new(ProtocolVersion::V1_20_1);
        let (tx, rx) = channel();
        let (mut conn, _stream) = socket_pair();

        handle_packet(
            &shared,
            Packet::OpenScreen {
                window_id: 2,
                menu_type: 0,
                title: "container.chest".into(),
            },
            &mut conn,
            &tx,
        )
        .unwrap();
        {
            let state = shared.state.read().unwrap();
            let container = state.container.as_ref().expect("container open");
            assert_eq!(container.window_id, 2);
            assert_eq!(container.title, "chest");
            assert!(container.slots.is_empty());
        }
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            Event::ContainerOpened { window_id, title, .. } => {
                assert_eq!(window_id, 2);
                assert_eq!(title, "chest");
            }
            other => panic!("expected ContainerOpened, got {other:?}"),
        }

        // full content arrives for that window
        handle_packet(
            &shared,
            Packet::WindowItems {
                window_id: 2,
                state_id: 7,
                slots: vec![(4, 1), (0, 0), (9, 3)],
                carried: (0, 0),
            },
            &mut conn,
            &tx,
        )
        .unwrap();
        {
            let state = shared.state.read().unwrap();
            let container = state.container.as_ref().unwrap();
            assert_eq!(container.state_id, 7);
            assert_eq!(container.slots[0], ItemStack { item_id: 4, count: 1 });
            assert_eq!(container.slots[2], ItemStack { item_id: 9, count: 3 });
            assert_eq!(container.find(9), Some((2, ItemStack { item_id: 9, count: 3 })));
            assert_eq!(container.count_of(4), 1);
            assert_eq!(container.count_of(0), 0);
        }
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            Event::ContainerUpdated { window_id } => assert_eq!(window_id, 2),
            other => panic!("expected ContainerUpdated, got {other:?}"),
        }

        // a single edit past the end grows the list
        handle_packet(
            &shared,
            Packet::SetContainerSlot {
                window_id: 2,
                state_id: 8,
                slot: 10,
                item_id: 1,
                count: 64,
            },
            &mut conn,
            &tx,
        )
        .unwrap();
        {
            let state = shared.state.read().unwrap();
            let container = state.container.as_ref().unwrap();
            assert_eq!(container.slots.len(), 11);
            assert_eq!(container.slots[10], ItemStack { item_id: 1, count: 64 });
            assert_eq!(container.state_id, 8);
        }
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            Event::ContainerSlotChanged { window_id, slot, item } => {
                assert_eq!(window_id, 2);
                assert_eq!(slot, 10);
                assert_eq!(item, ItemStack { item_id: 1, count: 64 });
            }
            other => panic!("expected ContainerSlotChanged, got {other:?}"),
        }

        // the server closes the window
        handle_packet(&shared, Packet::CloseContainer(2), &mut conn, &tx).unwrap();
        assert!(shared.state.read().unwrap().container.is_none());
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            Event::ContainerClosed { window_id } => assert_eq!(window_id, 2),
            other => panic!("expected ContainerClosed, got {other:?}"),
        }

        // closing an unrelated window is a no-op
        handle_packet(&shared, Packet::CloseContainer(5), &mut conn, &tx).unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
    }

    #[test]
    fn player_inventory_window_fills_inventory_and_hotbar() {
        let shared = BotShared::new(ProtocolVersion::V1_20_1);
        let (tx, _rx) = channel();
        let (mut conn, _stream) = socket_pair();

        let mut slots = vec![(0, 0); 46];
        slots[5] = (301, 1); // boots
        slots[36] = (99, 12); // hotbar slot 0
        handle_packet(
            &shared,
            Packet::WindowItems {
                window_id: 0,
                state_id: 3,
                slots,
                carried: (5, 2),
            },
            &mut conn,
            &tx,
        )
        .unwrap();
        let state = shared.state.read().unwrap();
        assert_eq!(state.inventory.len(), 46);
        assert_eq!(state.cursor_stack, ItemStack { item_id: 5, count: 2 });
        assert_eq!(state.inventory_state_id, 3);
        assert_eq!(state.inventory[5], ItemStack { item_id: 301, count: 1 });
        assert_eq!(state.hotbar[0], ItemStack { item_id: 99, count: 12 });
        assert_eq!(state.inventory[36], ItemStack { item_id: 99, count: 12 });
    }

    #[test]
    fn click_container_command_sends_the_expected_bytes() {
        let shared = BotShared::new(ProtocolVersion::V1_20_1);
        let (tx, _rx) = channel();
        let (mut conn, mut stream) = socket_pair();

        // open + content so the command picks up state_id 7
        handle_packet(
            &shared,
            Packet::OpenScreen {
                window_id: 2,
                menu_type: 0,
                title: "container.chest".into(),
            },
            &mut conn,
            &tx,
        )
        .unwrap();
        handle_packet(
            &shared,
            Packet::WindowItems {
                window_id: 2,
                state_id: 7,
                slots: vec![(0, 0); 27],
                carried: (0, 0),
            },
            &mut conn,
            &tx,
        )
        .unwrap();

        let mut st = loop_state(&shared);
        assert!(handle_command(
            &shared,
            &mut conn,
            &mut st,
            Command::ClickContainer {
                window_id: 2,
                slot: 10,
                button: 1,
                mode: ClickMode::QuickMove,
            },
            &tx,
        ));

        // decode the framed packet off the wire: VarInt length, VarInt id
        let mut buf = Vec::new();
        let mut chunk = [0u8; 256];
        let (id, payload);
        loop {
            {
                let mut r = menace_protocol::Reader::new(&buf);
                if let Ok(len) = r.varint() {
                    if let Ok(framed) = r.take(len as usize) {
                        // `framed` is the packet id + payload
                        let mut ir = menace_protocol::Reader::new(framed);
                        let id_value = ir.varint().unwrap();
                        let payload_value = ir.rest().to_vec();
                        id = id_value;
                        payload = payload_value;
                        break;
                    }
                }
            }
            let n = stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .and_then(|_| std::io::Read::read(&mut stream, &mut chunk))
                .unwrap();
            buf.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(id, menace_protocol::ids::serverbound::play::CLICK_CONTAINER);
        let mut r = menace_protocol::Reader::new(&payload);
        assert_eq!(r.u8().unwrap(), 2); // container id comes FIRST (1.20.1 spec)
        assert_eq!(r.varint().unwrap(), 7); // tracked state id
        assert_eq!(r.i16().unwrap(), 10); // slot
        assert_eq!(r.i8().unwrap(), 1); // button
        assert_eq!(r.varint().unwrap(), 1); // QuickMove
        assert_eq!(r.varint().unwrap(), 1); // one predicted changed slot ...
        assert_eq!(r.i16().unwrap(), 10); // ... at the clicked position
        assert!(!r.bool().unwrap()); // predicted item: empty slot
        assert!(!r.bool().unwrap()); // nothing on the cursor
        assert!(r.is_empty());
    }

    #[test]
    fn close_container_command_closes_and_notifies() {
        let shared = BotShared::new(ProtocolVersion::V1_20_1);
        let (tx, rx) = channel();
        let (mut conn, _stream) = socket_pair();

        // nothing open: a no-op without an event
        let mut st = loop_state(&shared);
        assert!(handle_command(&shared, &mut conn, &mut st, Command::CloseContainer, &tx));
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());

        handle_packet(
            &shared,
            Packet::OpenScreen {
                window_id: 3,
                menu_type: 2,
                title: "container.furnace".into(),
            },
            &mut conn,
            &tx,
        )
        .unwrap();
        // drain the ContainerOpened that OpenScreen queued
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            Event::ContainerOpened { window_id, .. } => assert_eq!(window_id, 3),
            other => panic!("expected ContainerOpened, got {other:?}"),
        }
        assert!(handle_command(&shared, &mut conn, &mut st, Command::CloseContainer, &tx));
        assert!(shared.state.read().unwrap().container.is_none());
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            Event::ContainerClosed { window_id } => assert_eq!(window_id, 3),
            other => panic!("expected ContainerClosed, got {other:?}"),
        }
    }
}
