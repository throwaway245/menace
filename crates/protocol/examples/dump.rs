//! Debug helper: log every packet the server sends during login/play.
use menace_protocol::{conn::Connection, serverbound as sb, ProtocolVersion};

fn main() {
    let addr = std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1:25565".into());
    let user = std::env::args().nth(2).unwrap_or_else(|| "Menace".into());
    let secs: u64 = std::env::args().nth(3).and_then(|s| s.parse().ok()).unwrap_or(10);
    let mut conn = Connection::connect(addr.as_str(), std::time::Duration::from_secs(10)).unwrap();
    let (id, payload) = sb::handshake(ProtocolVersion::V1_20_1.number(), "localhost", 25565, 2);
    conn.write_packet(id, &payload).unwrap();
    let (id, payload) = sb::login_start(&user, None);
    conn.write_packet(id, &payload).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let mut count = 0;
    while std::time::Instant::now() < deadline {
        match conn.read_packet() {
            Ok(body) => {
                count += 1;
                let (pid, used) = menace_protocol::buf::read_varint(&body).unwrap();
                let data = &body[used..];
                println!("pkt #{count} id=0x{pid:02X} len={} data[:32]={:02x?}", body.len(), &data[..data.len().min(32)]);
                if pid == 0x03 && body.len() < 20 {
                    println!("  (set compression)");
                }
                if pid == 0x28 {
                    println!("  (join game) — stopping");
                    break;
                }
            }
            Err(e) => {
                println!("read error: {}", e.0);
                break;
            }
        }
    }
}
