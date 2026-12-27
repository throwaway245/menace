//! Server list ping — the "multiplayer screen" handshake that needs no login.
//!
//! Useful on its own (server monitoring) and as the cheapest possible smoke test
//! that our framing, varints and JSON parser agree with a real server.

use std::time::Duration;

use crate::buf::{ProtoError, Reader, Result};
use crate::conn::Connection;
use crate::packets::StatusResponse;
use crate::serverbound;
use crate::ProtocolVersion;

pub fn ping(addr: &str, version: ProtocolVersion) -> Result<StatusResponse> {
    ping_with_timeout(addr, version, Duration::from_secs(10))
}

pub fn ping_with_timeout(
    addr: &str,
    version: ProtocolVersion,
    timeout: Duration,
) -> Result<StatusResponse> {
    let (host, port) = split_addr(addr)?;
    let mut conn = Connection::connect((host.as_str(), port), timeout)?;
    conn.set_read_timeout(Some(timeout))?;

    let (id, payload) = serverbound::handshake(version.number(), &host, port, 1);
    conn.write_packet(id, &payload)?;
    let (id, payload) = serverbound::status_request();
    conn.write_packet(id, &payload)?;

    let body = conn.read_packet()?;
    let mut r = Reader::new(&body);
    let packet_id = r.varint()?;
    if packet_id != crate::clientbound::status::STATUS_RESPONSE {
        return Err(ProtoError(format!(
            "expected status response, got packet {packet_id}"
        )));
    }
    let json = r.string()?;
    let mut response = StatusResponse::parse(&json)?;

    // Latency measurement: ping and time the echo.
    let start = std::time::Instant::now();
    let (id, payload) = serverbound::ping_request(0x0BEEF_CAFE);
    conn.write_packet(id, &payload)?;
    let body = conn.read_packet()?;
    let mut r = Reader::new(&body);
    let _ = r.varint()?;
    let _payload = r.i64()?;
    response.latency_ms = Some(start.elapsed().as_millis() as u64);
    conn.shutdown();
    Ok(response)
}

fn split_addr(addr: &str) -> Result<(String, u16)> {
    if let Some((host, port)) = addr.rsplit_once(':') {
        let port: u16 = port
            .parse()
            .map_err(|_| ProtoError(format!("bad port in {addr:?}")))?;
        Ok((host.to_string(), port))
    } else {
        Ok((addr.to_string(), 25565))
    }
}

#[cfg(test)]
mod tests {
    use super::split_addr;

    #[test]
    fn addresses() {
        assert_eq!(
            split_addr("localhost:25565").unwrap(),
            ("localhost".to_string(), 25565)
        );
        assert_eq!(split_addr("mc.example.com").unwrap().1, 25565);
    }
}
