//! `menace-gateway` — the browser half of the client.
//!
//! Serves the bundled WebGL client over HTTP and streams the bot's world to it
//! over a WebSocket, then feeds the browser's input back into the bot as
//! [`Command`]s.  HTTP and WebSocket are implemented from scratch (see
//! [`http`] and [`ws`]), so this crate adds no dependencies beyond SHA-1 for
//! the handshake.
//!
//! ```no_run
//! use std::sync::Arc;
//! use menace_bot::{Bot, BotConfig};
//! use menace_gateway::Gateway;
//!
//! let bot = Arc::new(Bot::connect(BotConfig::default())?);
//! let gateway = Gateway::start("0.0.0.0:8080", Arc::clone(&bot))?;
//! println!("play at {}", gateway.url());
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
#![forbid(unsafe_code)]


pub mod http;
pub mod proto;
pub mod ws;

use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use menace_bot::{Bot, Command, Face, Input, Task};
use menace_json::Json;

use http::{HttpServer, Request, Response};

const INDEX_HTML: &str = include_str!("../../../web/index.html");
const APP_JS: &str = include_str!("../../../web/app.js");
const STYLE_CSS: &str = include_str!("../../../web/style.css");
// Block texture atlas and index, built from the official client jar by
// tools/build_assets.py.  Embedded so the gateway stays a single binary.
/// Binary assets under `/assets/`: block and item atlases, the GUI sprite
/// sheets (hotbar, hearts, crosshair) and the font.  Path, type, bytes.
const BINARY_ASSETS: &[(&str, &str, &[u8])] = &[
    ("atlas.png", "image/png", include_bytes!("../../../web/assets/atlas.png")),
    ("atlas.json", "application/json; charset=utf-8", include_bytes!("../../../web/assets/atlas.json")),
    ("items.png", "image/png", include_bytes!("../../../web/assets/items.png")),
    ("items.json", "application/json; charset=utf-8", include_bytes!("../../../web/assets/items.json")),
    ("gui/widgets.png", "image/png", include_bytes!("../../../web/assets/gui/widgets.png")),
    ("gui/icons.png", "image/png", include_bytes!("../../../web/assets/gui/icons.png")),
    ("font/ascii.png", "image/png", include_bytes!("../../../web/assets/font/ascii.png")),
];

/// Web assets live in `web/` at the repo root.  Release builds embed them (the
/// binary is then self-contained); debug builds prefer the files on disk so the
/// browser client can be edited without recompiling the gateway.  Loading is
/// not cached: an edited file must show up on the next page refresh, which is
/// the whole point of the debug path.
fn asset(name: &str, embedded: &'static str) -> String {
    if cfg!(debug_assertions) {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../web/");
        if let Ok(text) = std::fs::read_to_string(format!("{path}{name}")) {
            return text;
        }
    }
    embedded.to_string()
}

/// How often the gateway pushes world deltas / state to browsers.
const PUMP_INTERVAL: Duration = Duration::from_millis(20);
/// How often the player/entity snapshot is sent.  40 ms keeps entity motion
/// smooth (the client interpolates in-between frames) at trivial bandwidth;
/// the old 80 ms made everything feel a notch laggy.
const STATE_INTERVAL: Duration = Duration::from_millis(40);
/// Upper bound on entities sent to a browser per snapshot.
const ENTITY_LIMIT: usize = 64;
/// How much recent chat a freshly (re)connected browser is replayed.  The
/// browser only displays the last few lines, but a small backlog makes a
/// page reload land in an already-live conversation instead of silence.
const CHAT_BACKLOG_LIMIT: usize = 100;

#[derive(Clone, Debug)]
pub enum Outgoing {
    Text(String),
    Binary(Vec<u8>),
    Close,
}

struct Client {
    id: u64,
    tx: Sender<Outgoing>,
    needs_full_sync: bool,
    /// Next chat sequence this client still needs.  `None` until the
    /// full-sync pass has replayed the backlog and positioned the cursor;
    /// per-client cursors (instead of one global one) are what let a
    /// reloaded page catch up without duplicating lines for everyone else.
    chat_seq: Option<u64>,
}

pub struct Gateway {
    port: u16,
    clients: Arc<Mutex<Vec<Client>>>,
    shutdown: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Gateway {
    pub fn start(addr: &str, bot: Arc<Bot>) -> std::io::Result<Gateway> {
        let server = HttpServer::bind(addr)?;
        let port = server.port;
        let clients: Arc<Mutex<Vec<Client>>> = Arc::new(Mutex::new(Vec::new()));
        let shutdown = server.shutdown_flag();
        let next_id = Arc::new(AtomicU64::new(1));

        // ---- HTTP threads (static files, status, websocket upgrade)
        let handler = {
            let bot = Arc::clone(&bot);
            let clients = Arc::clone(&clients);
            let next_id = Arc::clone(&next_id);
            let shutdown = Arc::clone(&shutdown);
            move |stream: TcpStream, request: Request| {
                handle_http(stream, &request, &bot, &clients, &next_id, &shutdown);
            }
        };
        let http_thread = std::thread::Builder::new()
            .name("menace-http".into())
            .spawn(move || server.run(handler))
            .map_err(std::io::Error::other)?;

        // ---- pump thread: world deltas + state for every browser
        let pump_thread = {
            let bot = Arc::clone(&bot);
            let clients = Arc::clone(&clients);
            let shutdown = Arc::clone(&shutdown);
            std::thread::Builder::new()
                .name("menace-pump".into())
                .spawn(move || pump_loop(bot, clients, shutdown))
                .map_err(std::io::Error::other)?
        };

        // ---- optional watchdog: `MENACE_DEBUG=1` prints who is stuck
        if std::env::var_os("MENACE_DEBUG").is_some() {
            let bot = Arc::clone(&bot);
            let clients = Arc::clone(&clients);
            let shutdown = Arc::clone(&shutdown);
            let _ = std::thread::Builder::new()
                .name("menace-watchdog".into())
                .spawn(move || {
                    let mut last_loop = 0u64;
                    let mut last_pump = 0u64;
                    while !shutdown.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_secs(3));
                        let shared = bot.shared();
                        let loop_now = menace_bot::bot::LOOP_HEARTBEAT.load(Ordering::Relaxed);
                        let pump_now = PUMP_HEARTBEAT.load(Ordering::Relaxed);
                        let state_free = shared.state.try_read().is_ok();
                        let state_wfree = shared.state.try_write().is_ok();
                        let world_free = shared.world.try_read().is_ok();
                        let clients_free = clients.try_lock().is_ok();
                        eprintln!(
                            "[watchdog] loop {loop_now} (+{}) stage {} trace {} | pump {pump_now} (+{}) trace {} | state read:{} write:{} world:{} clients:{} | chunks {}",
                            loop_now - last_loop,
                            menace_bot::bot::LOOP_STAGE.load(Ordering::Relaxed),
                            menace_bot::bot::LOCK_TRACE.load(Ordering::Relaxed),
                            PUMP_TRACE.load(Ordering::Relaxed),
                            pump_now - last_pump,
                            if state_free { "free" } else { "BUSY" },
                            if state_wfree { "free" } else { "BUSY" },
                            if world_free { "free" } else { "BUSY" },
                            if clients_free { "free" } else { "BUSY" },
                            bot.world().chunk_count(),
                        );
                        last_loop = loop_now;
                        last_pump = pump_now;
                    }
                });
        }

        Ok(Gateway {
            port,
            clients,
            shutdown,
            threads: Mutex::new(vec![http_thread, pump_thread]),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn client_count(&self) -> usize {
        self.clients.lock().unwrap().len()
    }

    pub fn url(&self) -> String {
        format!("http://localhost:{}", self.port)
    }

    pub fn stop(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        {
            let mut clients = self.clients.lock().unwrap();
            for client in clients.iter() {
                let _ = client.tx.send(Outgoing::Close);
            }
            clients.clear();
        }
        for thread in self.threads.lock().unwrap().drain(..) {
            let _ = thread.join();
        }
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }
}

fn handle_http(
    mut stream: TcpStream,
    request: &Request,
    bot: &Arc<Bot>,
    clients: &Arc<Mutex<Vec<Client>>>,
    next_id: &Arc<AtomicU64>,
    shutdown: &Arc<AtomicBool>,
) {
    match request.path.as_str() {
        "/" | "/index.html" => {
            let _ = http::write_response(
                &mut stream,
                &Response::ok("text/html; charset=utf-8", asset("index.html", INDEX_HTML)),
            );
        }
        "/app.js" => {
            let _ = http::write_response(
                &mut stream,
                &Response::ok(
                    "application/javascript; charset=utf-8",
                    asset("app.js", APP_JS),
                ),
            );
        }
        path if path.starts_with("/assets/") => {
            let name = &path["/assets/".len()..];
            if let Some((_, content_type, bytes)) = BINARY_ASSETS.iter().find(|(n, _, _)| *n == name)
            {
                let _ = http::write_response(
                    &mut stream,
                    &Response::ok(content_type, bytes.to_vec()),
                );
            } else if (name.starts_with("entity/")
                || name.starts_with("armor/")
                || name.starts_with("environment/"))
                && name.ends_with(".png")
                && !name.contains("..")
                && !name.contains('\\')
            {
                let disk = format!("{}{}", concat!(env!("CARGO_MANIFEST_DIR"), "/../../web/assets/"), name);
                match std::fs::read(&disk) {
                    Ok(bytes) => {
                        let _ = http::write_response(&mut stream, &Response::ok("image/png", bytes));
                    }
                    Err(_) => {
                        let _ = http::write_response(&mut stream, &Response::not_found());
                    }
                }
            } else {
                let _ = http::write_response(&mut stream, &Response::not_found());
            }
        }
        "/style.css" => {
            let _ = http::write_response(
                &mut stream,
                &Response::ok("text/css; charset=utf-8", asset("style.css", STYLE_CSS)),
            );
        }
        "/api/status" => {
            let state = bot.state();
            let body = Json::obj()
                .with("username", state.username.clone())
                .with("connected", bot.is_connected())
                .with("gamemode", state.gamemode as i64)
                .with("dimension", state.dimension.clone())
                .with(
                    "position",
                    Json::Array(vec![
                        Json::Float(state.position.x),
                        Json::Float(state.position.y),
                        Json::Float(state.position.z),
                    ]),
                )
                .with("chunks", bot.world().chunk_count() as i64)
                .with("tick", bot.tick() as i64)
                .with("clients", clients.lock().unwrap().len() as i64)
                .with("version", "1.20.1")
                .to_string();
            let _ = http::write_response(&mut stream, &Response::json(body));
        }
        // Server-truth block query: the page's own world is edited optimistically
        // when you dig, so this is the only way to check what the server thinks.
        "/api/block" => {
            match block_query(&request.query, &bot) {
                Some((x, y, z, name)) => {
                    let body = Json::obj()
                        .with("x", x as i64)
                        .with("y", y as i64)
                        .with("z", z as i64)
                        .with("name", name)
                        .to_string();
                    let _ = http::write_response(&mut stream, &Response::json(body));
                }
                None => {
                    let _ = http::write_response(
                        &mut stream,
                        &Response::text(400, "expected ?x=<int>&y=<int>&z=<int>"),
                    );
                }
            }
        }
        "/ws" => {
            if !request.wants_websocket() {
                let _ = http::write_response(
                    &mut stream,
                    &Response::text(426, "this endpoint needs a WebSocket upgrade"),
                );
                return;
            }
            let id = next_id.fetch_add(1, Ordering::SeqCst);
            spawn_client(
                stream,
                request,
                id,
                Arc::clone(bot),
                Arc::clone(clients),
                Arc::clone(shutdown),
            );
        }
        _ => {
            let _ = http::write_response(&mut stream, &Response::not_found());
        }
    }
}

/// Pull `x`, `y`, `z` out of a query string, ignoring anything else.
fn query_xyz(query: &str) -> Option<(i32, i32, i32)> {
    let mut x = None;
    let mut y = None;
    let mut z = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let Ok(parsed) = value.parse::<i32>() else {
            continue;
        };
        match key {
            "x" => x = Some(parsed),
            "y" => y = Some(parsed),
            "z" => z = Some(parsed),
            _ => {}
        }
    }
    Some((x?, y?, z?))
}

/// `GET /api/block?x=&y=&z=` — one block, read out of the bot's world.
fn block_query(query: &str, bot: &Arc<Bot>) -> Option<(i32, i32, i32, String)> {
    let (x, y, z) = query_xyz(query)?;
    let world = bot.world();
    let state = world.get_block(x, y, z);
    let name = menace_world::BlockTable::get().name(state).to_string();
    Some((x, y, z, name))
}

fn spawn_client(
    stream: TcpStream,
    request: &Request,
    id: u64,
    bot: Arc<Bot>,
    clients: Arc<Mutex<Vec<Client>>>,
    shutdown: Arc<AtomicBool>,
) {
    let mut socket = match ws::WebSocket::accept(stream, request) {
        Ok(socket) => socket,
        Err(_) => return,
    };

    let mut write_socket = match socket.try_clone() {
        Ok(socket) => socket,
        Err(_) => return,
    };

    let (tx, rx) = channel::<Outgoing>();
    clients.lock().unwrap().push(Client {
        id,
        tx,
        needs_full_sync: true,
        chat_seq: None,
    });

    // ---- writer thread: the only place that touches the socket for writes
    let writer = {
        std::thread::Builder::new()
            .name(format!("menace-ws-{id}"))
            .spawn(move || {
                while let Ok(message) = rx.recv() {
                    // A full-world sync can stall here while the browser
                    // decodes/meshes, and on some platforms a momentarily
                    // full send buffer surfaces as WouldBlock/TimedOut
                    // rather than a blocking write.  Retry those for a
                    // generous window instead of killing the connection;
                    // only a real socket error ends the writer.
                    let mut retries = 0u32;
                    let fatal = loop {
                        let result = match &message {
                            Outgoing::Text(text) => write_socket.send_text(text),
                            Outgoing::Binary(data) => write_socket.send_binary(data),
                            Outgoing::Close => write_socket.send_close(1000, "bye"),
                        };
                        match result {
                            Ok(()) => break matches!(message, Outgoing::Close),
                            Err(e)
                                if (e.kind() == std::io::ErrorKind::WouldBlock
                                    || e.kind() == std::io::ErrorKind::TimedOut)
                                    && retries < 12_000 =>
                            {
                                retries += 1;
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(_) => break true,
                        }
                    };
                    if fatal {
                        break;
                    }
                }
                // Wake the reader side: dropping only this clone would
                // leave the socket open (the reader still holds it), so a
                // dead writer could otherwise leave a half-registered
                // client whose outgoing chat still works but which never
                // receives another frame.
                let _ = write_socket.stream().shutdown(std::net::Shutdown::Both);
            })
            .ok()
    };

    // ---- read loop on this thread
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        match socket.read_message() {
            Ok(Some(message)) => {
                if let Some(text) = message.as_str() {
                    handle_client_message(&bot, text);
                }
            }
            Ok(None) => {}
            Err(_) => break,
        }
    }

    {
        let mut list = clients.lock().unwrap();
        list.retain(|c| c.id != id);
    }
    // Interrupt a writer blocked in send_* on a peer that stopped reading,
    // so the join below cannot hang the per-client thread forever.
    let _ = socket.stream().shutdown(std::net::Shutdown::Both);
    if let Some(writer) = writer {
        let _ = writer.join();
    }
}

/// Commands coming from the browser, as JSON.
fn handle_client_message(bot: &Arc<Bot>, text: &str) {
    let json = match Json::parse(text) {
        Ok(json) => json,
        Err(_) => return,
    };
    let kind = json.get("t").and_then(|v| v.as_str()).unwrap_or("");
    let num = |name: &str| json.get(name).and_then(|v| v.as_f64());
    let int = |name: &str| json.get(name).and_then(|v| v.as_i64());

    match kind {
        "input" => {
            bot.set_input(Input {
                forward: num("forward").unwrap_or(0.0) as f32,
                strafe: num("strafe").unwrap_or(0.0) as f32,
                jump: json.get("jump").and_then(|v| v.as_bool()).unwrap_or(false),
                sneak: json.get("sneak").and_then(|v| v.as_bool()).unwrap_or(false),
                sprint: json.get("sprint").and_then(|v| v.as_bool()).unwrap_or(false),
                yaw: num("yaw").map(|v| v as f32),
                pitch: num("pitch").map(|v| v as f32),
            });
        }
        "chat" => {
            // `message` is what the bundled client sends; `text` is accepted too
            // so scripts do not have to guess.
            let message = json
                .get("message")
                .and_then(|v| v.as_str())
                .or_else(|| json.get("text").and_then(|v| v.as_str()));
            if let Some(message) = message {
                if let Some(command) = message.strip_prefix('/') {
                    bot.perform(command);
                } else {
                    bot.say(message);
                }
            }
        }
        "break" => {
            if let (Some(x), Some(y), Some(z)) = (int("x"), int("y"), int("z")) {
                bot.break_block(x as i32, y as i32, z as i32);
            }
        }
        "place" => {
            if let (Some(x), Some(y), Some(z)) = (int("x"), int("y"), int("z")) {
                let face = Face::from_u8(int("face").unwrap_or(1) as u8);
                // optional hit position inside the block ([x,y,z], 0..1);
                // older clients omit it and get the block centre
                let cursor = match json.get("cursor") {
                    Some(menace_json::Json::Array(a)) if a.len() == 3 => {
                        let c = |i: usize| a[i].as_f64().unwrap_or(0.5).clamp(0.0, 1.0) as f32;
                        (c(0), c(1), c(2))
                    }
                    _ => (0.5, 0.5, 0.5),
                };
                let offhand = int("hand").unwrap_or(0) == 1;
                bot.place_block_with_cursor_hand(x as i32, y as i32, z as i32, face, cursor, offhand);
            }
        }
        "swing" => {
            let hand = if int("hand").unwrap_or(0) == 1 {
                menace_bot::Hand::Off
            } else {
                menace_bot::Hand::Main
            };
            bot.swing_hand(hand);
        }
        "drop" => {
            let all = json.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
            bot.drop_held_item(all);
        }
        "close_container" => bot.close_container(),
        "attack" => {
            if let Some(id) = int("id") {
                bot.attack(id as i32);
            }
        }
        // right-click with the held item in air — e.g. Hypixel's game-menu
        // compass
        "use" => {
            let hand = if int("hand").unwrap_or(0) == 1 {
                menace_bot::Hand::Off
            } else {
                menace_bot::Hand::Main
            };
            bot.use_item(hand);
        }
        // click a slot in an open container (game menu, chest, ...)
        "click" => {
            let window = int("window_id").unwrap_or(-1);
            let slot = int("slot").unwrap_or(-1);
            let button = int("button").unwrap_or(0) as i8;
            let mode = match json.get("mode").and_then(|v| v.as_str()).unwrap_or("pickup") {
                "quick_move" => menace_bot::ClickMode::QuickMove,
                "swap" => menace_bot::ClickMode::Swap,
                "clone" => menace_bot::ClickMode::Clone,
                "throw" => menace_bot::ClickMode::Throw,
                _ => menace_bot::ClickMode::Pickup,
            };
            if window >= 0 && slot >= 0 {
                bot.click_container(window as u8, slot as i16, button, mode);
            }
        }
        "use_entity" => {
            if let Some(id) = int("id") {
                let hand = if int("hand").unwrap_or(0) == 1 {
                    menace_bot::Hand::Off
                } else {
                    menace_bot::Hand::Main
                };
                bot.use_entity(id as i32, hand);
            }
        }
        "view_distance" => {
            if let Some(d) = int("distance") {
                bot.set_view_distance(d.clamp(2, 32) as i8);
            }
        }
        "goto" => {
            if let (Some(x), Some(z)) = (num("x"), num("z")) {
                bot.goto(x, z);
            }
        }
        // click orders from the top-down view
        "order" => {
            let task = match json.get("kind").and_then(|v| v.as_str()) {
                Some("move") => match (int("x"), int("y"), int("z")) {
                    (Some(x), Some(y), Some(z)) => Some(Task::MoveTo {
                        x: x as i32,
                        y: y as i32,
                        z: z as i32,
                    }),
                    _ => None,
                },
                Some("attack") => int("id").map(|id| Task::Attack { entity_id: id as i32 }),
                Some("use") => match (int("x"), int("y"), int("z")) {
                    (Some(x), Some(y), Some(z)) => Some(Task::Use {
                        x: x as i32,
                        y: y as i32,
                        z: z as i32,
                    }),
                    _ => None,
                },
                _ => None,
            };
            if let Some(task) = task {
                bot.order(task);
            }
        }
        "cancel_order" => bot.cancel_order(),
        "look" => {
            if let (Some(yaw), Some(pitch)) = (num("yaw"), num("pitch")) {
                bot.look(yaw as f32, pitch as f32);
            }
        }
        "slot" => {
            if let Some(slot) = int("slot") {
                bot.set_held_slot(slot as i8);
            }
        }
        "give" => {
            let item = json.get("item").and_then(|v| v.as_str()).unwrap_or("stone");
            let slot = int("slot").unwrap_or(0) as i8;
            let count = int("count").unwrap_or(64).clamp(1, 64) as i8;
            bot.creative_slot(slot, item, count);
        }
        "respawn" => bot.respawn(),
        "fly" => {
            let flying = json.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
            bot.set_flying(flying);
        }
        "jump" => bot.jump(),
        "jump_boost" => {
            bot.send(Command::SetInput(Input {
                jump: true,
                ..Default::default()
            }));
        }
        "disconnect" => bot.disconnect(),
        "goto_spawn" => {
            let (x, z) = bot
                .state()
                .spawn
                .map(|p| (p.x, p.z))
                .unwrap_or((0.0, 0.0));
            bot.send(Command::Goto {
                x,
                z,
                tolerance: 1.0,
            });
        }
        _ => {}
    }
}

/// Bumped every pump iteration so the watchdog can see a stall.
static PUMP_HEARTBEAT: AtomicU64 = AtomicU64::new(0);
/// Where the pump thread currently is (diagnostics only).
static PUMP_TRACE: AtomicU64 = AtomicU64::new(0);

#[inline]
fn ptrace(code: u64) {
    PUMP_TRACE.store(code, Ordering::Relaxed);
}

/// The world streaming loop.
fn pump_loop(bot: Arc<Bot>, clients: Arc<Mutex<Vec<Client>>>, shutdown: Arc<AtomicBool>) {
    let block_table = proto::encode_block_table();
    let mut last_state = Instant::now() - STATE_INTERVAL;

    while !shutdown.load(Ordering::SeqCst) {
        let start = Instant::now();
        PUMP_HEARTBEAT.fetch_add(1, Ordering::Relaxed);

        // --- clients that just connected get the whole world first
        let needs_full: Vec<u64> = {
            let mut list = clients.lock().unwrap();
            let mut ids = Vec::new();
            for client in list.iter_mut() {
                if client.needs_full_sync {
                    client.needs_full_sync = false;
                    ids.push(client.id);
                }
            }
            ids
        };
        if !needs_full.is_empty() {
            ptrace(1);
            let state = bot.state();
            ptrace(2);
            let world = bot.world();
            let hello = proto::encode_hello(
                &state.username,
                &bot.config().address,
                &state.dimension,
                world.min_y,
                world.height,
                "1.20.1",
            );
            ptrace(3);
            let chunks: Vec<(i32, i32)> = world.chunks.keys().copied().collect();
            let mut payloads: Vec<Vec<u8>> = Vec::with_capacity(chunks.len());
            for (cx, cz) in chunks {
                if let Some(bytes) = proto::encode_chunk(&world, cx, cz) {
                    payloads.push(bytes);
                }
            }
            drop(world);
            ptrace(4);

            // Chat backlog for the newcomer(s): replay the tail of the log
            // and park each new client's cursor just past it, so lines
            // that arrived while no page was open are not lost and lines
            // already in the backlog are not sent twice.
            let (chat_backlog, next_chat_seq) = {
                let log = bot.shared().chat.read().unwrap();
                let skip = log.len().saturating_sub(CHAT_BACKLOG_LIMIT);
                let backlog: Vec<Outgoing> = log
                    .iter()
                    .skip(skip)
                    .map(|entry| {
                        Outgoing::Text(proto::encode_chat(
                            entry.seq,
                            &entry.plain,
                            &entry.raw_json,
                            entry.sender_name.as_deref(),
                            entry.overlay,
                        ))
                    })
                    .collect();
                let next = log.back().map(|entry| entry.seq + 1).unwrap_or(0);
                (backlog, next)
            };

            let mut list = clients.lock().unwrap();
            ptrace(5);
            for client in list.iter_mut().filter(|c| needs_full.contains(&c.id)) {
                let _ = client.tx.send(Outgoing::Text(hello.clone()));
                let _ = client.tx.send(Outgoing::Binary(block_table.clone()));
                for payload in &payloads {
                    let _ = client.tx.send(Outgoing::Binary(payload.clone()));
                }
                for message in &chat_backlog {
                    let _ = client.tx.send(message.clone());
                }
                client.chat_seq = Some(next_chat_seq);
            }
            drop(list);
        }

        // --- world deltas
        ptrace(6);
        let dirty = bot.shared().take_dirty_chunks();
        ptrace(7);
        if !dirty.is_empty() {
            let world = bot.world();
            let mut messages = Vec::new();
            for (x, z) in dirty {
                if world.chunks.contains_key(&(x, z)) {
                    if let Some(bytes) = proto::encode_chunk(&world, x, z) {
                        messages.push(Outgoing::Binary(bytes));
                    }
                } else {
                    messages.push(Outgoing::Binary(proto::encode_unload(x, z)));
                }
            }
            drop(world);
            let list = clients.lock().unwrap();
            for client in list.iter() {
                for message in &messages {
                    let _ = client.tx.send(message.clone());
                }
            }
        }

        ptrace(8);
        let changes = bot.shared().take_block_changes();
        ptrace(9);
        if !changes.is_empty() {
            let message = Outgoing::Binary(proto::encode_blocks(&changes));
            let list = clients.lock().unwrap();
            for client in list.iter() {
                let _ = client.tx.send(message.clone());
            }
        }

        // --- chat (per-client cursors: a client whose cursor is not
        // positioned yet is still in its full-sync pass and gets the
        // backlog from there, never a duplicate stream from here).
        // Encode only from the slowest positioned client's cursor:
        // older entries have already been delivered to everyone who
        // could still receive them, and re-encoding the whole
        // 500-entry log every pump tick was pure waste.  With no
        // positioned client there is nobody to encode for — the log
        // retains its tail and the next full sync replays it.
        let min_cursor = {
            let list = clients.lock().unwrap();
            list.iter().filter_map(|client| client.chat_seq).min()
        };
        let chat_entries: Vec<(u64, Outgoing)> = match min_cursor {
            None => Vec::new(),
            Some(min_cursor) => {
                ptrace(10);
                let log = bot.shared().chat.read().unwrap();
                ptrace(11);
                log.iter()
                    .filter(|entry| entry.seq >= min_cursor)
                    .map(|entry| {
                        (
                            entry.seq,
                            Outgoing::Text(proto::encode_chat(
                                entry.seq,
                                &entry.plain,
                                &entry.raw_json,
                                entry.sender_name.as_deref(),
                                entry.overlay,
                            )),
                        )
                    })
                    .collect()
            }
        };
        if !chat_entries.is_empty() {
            let mut list = clients.lock().unwrap();
            for client in list.iter_mut() {
                if let Some(cursor) = client.chat_seq {
                    let mut next = cursor;
                    for (seq, message) in &chat_entries {
                        if *seq >= cursor {
                            let _ = client.tx.send(message.clone());
                            next = *seq + 1;
                        }
                    }
                    client.chat_seq = Some(next);
                }
            }
            drop(list);
        }

        // --- player + entity snapshot (nothing to encode without clients,
        // but the drains below still have to run so the queues stay bounded)
        if last_state.elapsed() >= STATE_INTERVAL {
            last_state = Instant::now();
            if clients.lock().unwrap().is_empty() {
                let _ = bot.shared().take_dirty_chunks();
                let _ = bot.shared().take_block_changes();
                ptrace(12);
            } else {
            ptrace(12);
            let snapshot = bot.shared().snapshot();
            ptrace(13);
            // Nearest first: the cap below must drop far-away entities, not the
            // ones the player can click on.
            let here = snapshot.player.position;
            let mut entities: Vec<_> = snapshot.entities.values().cloned().collect();
            entities.sort_by(|a, b| {
                let da = a.position.distance_to(here);
                let db = b.position.distance_to(here);
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            });
            let players: Vec<_> = snapshot.players.values().cloned().collect();
            let json = proto::encode_state(
                &snapshot.player,
                &entities,
                &players,
                ENTITY_LIMIT,
                bot.tick(),
                bot.latency_ms(),
                bot.is_connected(),
            );
            let list = clients.lock().unwrap();
            for client in list.iter() {
                let _ = client.tx.send(Outgoing::Text(json.clone()));
            }
            }
        }

        let elapsed = start.elapsed();
        if elapsed < PUMP_INTERVAL {
            std::thread::sleep(PUMP_INTERVAL - elapsed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_query_parses_coordinates() {
        assert_eq!(query_xyz("x=1&y=-64&z=30"), Some((1, -64, 30)));
        assert_eq!(query_xyz("z=7&x=-3&y=69"), Some((-3, 69, 7)));
        // extra parameters are ignored, junk is a 400 rather than a panic
        assert_eq!(query_xyz("x=1&y=2&z=3&unit=1"), Some((1, 2, 3)));
        assert_eq!(query_xyz("x=1&y=2"), None);
        assert_eq!(query_xyz("x=1&y=two&z=3"), None);
    }

    #[test]
    fn outgoing_messages_are_cloneable_and_debuggable() {
        let message = Outgoing::Text("hi".into());
        let copy = message.clone();
        assert!(format!("{copy:?}").contains("hi"));
    }
}
