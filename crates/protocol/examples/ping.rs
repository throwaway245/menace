//! Minimal server list ping: `cargo run -p menace-protocol --example ping -- 127.0.0.1:25565`
fn main() {
    let addr = std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1:25565".into());
    match menace_protocol::status::ping(&addr, menace_protocol::ProtocolVersion::V1_20_1) {
        Ok(info) => {
            println!("version:    {} (protocol {})", info.version_name, info.protocol);
            println!("players:    {}/{}", info.players_online, info.players_max);
            println!("motd:       {}", info.description);
            println!("favicon:    {}", if info.favicon.is_some() { "yes" } else { "no" });
        }
        Err(e) => {
            eprintln!("ping failed: {e}");
            std::process::exit(1);
        }
    }
}
