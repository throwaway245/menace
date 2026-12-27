//! The `menace` command line client.
//!
//! Connects to a Minecraft server and either serves the browser client or runs
//! headless with a small REPL.
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

use menace_bot::{Auth, Bot, BotConfig, Event, Face, Input, ProtocolVersion};

const DEFAULT_PORT: u16 = 8080;

struct Options {
    server: String,
    username: String,
    port: u16,
    headless: bool,
    online: bool,
    view_distance: Option<i8>,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            server: "127.0.0.1:25565".into(),
            username: "Menace".into(),
            port: DEFAULT_PORT,
            headless: false,
            online: false,
            view_distance: None,
        }
    }
}

fn usage() -> String {
    format!(
        "\
menace {version} — a Minecraft Java Edition client in Rust

USAGE:
    menace [OPTIONS]

OPTIONS:
    -s, --server <HOST:PORT>   server to join            [default: 127.0.0.1:25565]
    -u, --username <NAME>      account name              [default: Menace]
    -p, --port <PORT>          browser UI port           [default: {port}]
        --online               use a Microsoft account instead of offline mode
        --view-distance <N>    request a smaller view distance
        --headless             no browser UI, run a REPL on stdin
    -h, --help                 print this help
    -V, --version              print the version

EXAMPLES:
    menace --server play.example.net:25565 --username Steve
    menace --headless --server 127.0.0.1:25565

The browser UI is served on http://localhost:<PORT>/ — click to capture the
mouse and play.  While it runs the process also exposes a JSON status endpoint
at /api/status and a WebSocket at /ws.
",
        version = env!("CARGO_PKG_VERSION"),
        port = DEFAULT_PORT
    )
}

fn parse_args() -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| -> Result<String, String> {
            args.next()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{}", usage());
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("menace {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "-s" | "--server" => options.server = value("--server")?,
            "-u" | "--username" => options.username = value("--username")?,
            "-p" | "--port" => {
                options.port = value("--port")?
                    .parse()
                    .map_err(|_| "--port must be a number".to_string())?
            }
            "--online" => options.online = true,
            "--headless" => options.headless = true,
            "--protocol" => {
                // only 1.20.1 is spoken today; accept the number for clarity
                let number: i32 = value("--protocol")?
                    .parse()
                    .map_err(|_| "--protocol must be a number".to_string())?;
                if number != 763 {
                    return Err(format!(
                        "protocol {number} is not supported yet (this client speaks 763 = 1.20.1)"
                    ));
                }
            }
            "--view-distance" => {
                options.view_distance = Some(
                    value("--view-distance")?
                        .parse()
                        .map_err(|_| "--view-distance must be a number (1-32)".to_string())?,
                )
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(options)
}

fn main() {
    let options = match parse_args() {
        Ok(options) => options,
        Err(message) => {
            eprintln!("menace: {message}\n");
            eprint!("{}", usage());
            std::process::exit(2);
        }
    };

    if let Err(message) = run(options) {
        eprintln!("menace: {message}");
        std::process::exit(1);
    }
}

fn run(options: Options) -> Result<(), String> {
    println!("menace {} — Minecraft Java Edition client", env!("CARGO_PKG_VERSION"));
    println!("  server   {}", options.server);
    println!("  username {}", options.username);

    if options.online {
        return Err("Microsoft authentication is not implemented yet; \n\
       join an online-mode=false server instead (or remove --online)"
            .into());
    }

    let mut config = BotConfig {
        address: options.server.clone(),
        username: options.username.clone(),
        protocol: ProtocolVersion::V1_20_1,
        auth: Auth::Offline,
        ..Default::default()
    };
    if let Some(distance) = options.view_distance {
        config.view_distance = distance;
    }

    let bot = Arc::new(Bot::connect(config).map_err(|e| e.to_string())?);
    let state = bot.state();
    println!(
        "  joined   {} as {} (entity {}, gamemode {}, {} chunks)",
        state.dimension,
        state.username,
        state.entity_id,
        state.gamemode,
        bot.world().chunk_count()
    );

    if options.headless {
        return repl(bot);
    }

    let gateway = menace_gateway::Gateway::start(
        &format!("0.0.0.0:{}", options.port),
        Arc::clone(&bot),
    )
    .map_err(|e| format!("cannot listen on port {}: {e}", options.port))?;

    println!();
    println!("  ▶  play at {}", gateway.url());
    println!("     status  {}/api/status", gateway.url());
    println!("     (ctrl-c to quit)");
    println!();

    // print chat and notable events while the browser does the work
    loop {
        match bot.next_event_timeout(Duration::from_millis(500)) {
            Some(Event::Chat(entry)) if !entry.plain.is_empty() => {
                println!("[chat] {}", entry.plain);
            }
            Some(Event::Disconnected { reason }) => {
                println!("disconnected: {reason}");
                return Ok(());
            }
            Some(_) => {}
            None => {
                if !bot.is_connected() {
                    println!("connection closed");
                    return Ok(());
                }
            }
        }
    }
}

/// A tiny REPL for headless use, mostly so the library is easy to poke at by
/// hand.  Each line is a command:
///
/// ```text
/// say hello            dig 12 -60 4          place 12 -61 4 top
/// goto 100 200         look 90 0            input w
/// stop                 status
/// ```
fn repl(bot: Arc<Bot>) -> Result<(), String> {
    println!();
    println!("headless — type 'help' for commands, ctrl-d to quit");
    let stdin = std::io::stdin();
    loop {
        // events first, so chat shows up between inputs
        while let Some(event) = bot.poll_event() {
            match event {
                Event::Chat(entry) => println!("[chat] {}", entry.plain),
                Event::Died { message } => {
                    println!("[event] you died{}", message.map(|m| format!(": {m}")).unwrap_or_default())
                }
                Event::Respawned => println!("[event] respawned"),
                Event::Disconnected { reason } => {
                    println!("[event] disconnected: {reason}");
                    return Ok(());
                }
                other => println!("[event] {other:?}"),
            }
        }

        let mut line = String::new();
        match stdin.read_line(&mut line) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(e) => return Err(e.to_string()),
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let command = parts.next().unwrap_or("");
        let args: Vec<&str> = parts.collect();
        let number = |index: usize| -> Option<f64> { args.get(index)?.parse().ok() };

        match command {
            "help" | "?" => {
                println!("say <text>      send a chat message");
                println!("goto <x> <z>    walk to a position");
                println!("dig <x> <y> <z> break a block");
                println!("place <x> <y> <z> [top|bottom|north|south|west|east]");
                println!("look <yaw> <pitch>");
                println!("input <w|a|s|d> [stop]");
                println!("jump | respawn | status | stop");
            }
            "say" => bot.say(args.join(" ")),
            "goto" => match (number(0), number(1)) {
                (Some(x), Some(z)) => bot.goto(x, z),
                _ => println!("usage: goto <x> <z>"),
            },
            "dig" => match (number(0), number(1), number(2)) {
                (Some(x), Some(y), Some(z)) => bot.break_block(x as i32, y as i32, z as i32),
                _ => println!("usage: dig <x> <y> <z>"),
            },
            "place" => {
                let face = match args.get(3).copied().unwrap_or("top") {
                    "bottom" | "down" => Face::Bottom,
                    "north" => Face::North,
                    "south" => Face::South,
                    "west" => Face::West,
                    "east" => Face::East,
                    _ => Face::Top,
                };
                match (number(0), number(1), number(2)) {
                    (Some(x), Some(y), Some(z)) => {
                        bot.place_block(x as i32, y as i32, z as i32, face)
                    }
                    _ => println!("usage: place <x> <y> <z> [face]"),
                }
            }
            "look" => {
                let yaw = number(0).unwrap_or(0.0) as f32;
                let pitch = number(1).unwrap_or(0.0) as f32;
                bot.look(yaw, pitch);
            }
            "input" => {
                let input = match args.first().copied().unwrap_or("") {
                    "w" => Input::new(1.0, 0.0),
                    "s" => Input::new(-1.0, 0.0),
                    "a" => Input::new(0.0, -1.0),
                    "d" => Input::new(0.0, 1.0),
                    _ => Input::default(),
                };
                bot.set_input(input);
            }
            "jump" => bot.jump(),
            "respawn" => bot.respawn(),
            "status" => {
                let state = bot.state();
                println!(
                    "pos ({:.2}, {:.2}, {:.2}) yaw {:.1} pitch {:.1} health {} chunks {} ping {}ms",
                    state.position.x,
                    state.position.y,
                    state.position.z,
                    state.yaw,
                    state.pitch,
                    state.health,
                    bot.world().chunk_count(),
                    bot.latency_ms()
                );
            }
            "stop" | "quit" | "exit" => {
                bot.disconnect();
                return Ok(());
            }
            other => println!("unknown command: {other} (try 'help')"),
        }
        // let the loop pick the command up
        std::thread::sleep(Duration::from_millis(50));
    }
}
