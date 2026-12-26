//! End-to-end test of the browser transport against a *real* Minecraft server.
//!
//! Ignored by default because it needs a vanilla 1.20.1 server with
//! `online-mode=false`.  Run it with:
//!
//! ```text
//! MENACE_TEST_SERVER=127.0.0.1:25565 \
//!   cargo test -p menace-gateway --test live_bot -- --ignored --nocapture
//! ```
//!
//! It starts a real `Bot`, serves the gateway on an ephemeral port, performs the
//! WebSocket handshake by hand (exactly what a browser does), and checks that:
//!
//! 1. the block table arrives as a binary frame,
//! 2. `hello` and `state` arrive as JSON,
//! 3. /api/status answers over plain HTTP,
//! 4. a chat message sent through the socket reaches the server and comes back.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use menace_bot::{Bot, BotConfig, Event};
use menace_gateway::Gateway;

fn server_address() -> Option<String> {
    std::env::var("MENACE_TEST_SERVER").ok()
}

/// Minimal client-side WebSocket frame reader (server frames are never masked).
/// Read one frame, returning `None` for binary frames, and tolerate timeouts.
fn read_frame_soft(stream: &mut TcpStream) -> std::io::Result<Option<String>> {
    let mut head = [0u8; 2];
    stream.read_exact(&mut head)?;
    let opcode = head[0] & 0x0F;
    let mut len = (head[1] & 0x7F) as usize;
    if len == 126 {
        let mut ext = [0u8; 2];
        stream.read_exact(&mut ext)?;
        len = u16::from_be_bytes(ext) as usize;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        stream.read_exact(&mut ext)?;
        len = u64::from_be_bytes(ext) as usize;
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut payload)?;
    }
    if opcode == 0x1 {
        Ok(Some(String::from_utf8_lossy(&payload).into_owned()))
    } else {
        Ok(None)
    }
}

fn read_frame(stream: &mut TcpStream) -> Vec<u8> {
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).expect("frame header");
    let opcode = head[0] & 0x0F;
    let mut len = (head[1] & 0x7F) as usize;
    if len == 126 {
        let mut ext = [0u8; 2];
        stream.read_exact(&mut ext).expect("len16");
        len = u16::from_be_bytes(ext) as usize;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        stream.read_exact(&mut ext).expect("len64");
        len = u64::from_be_bytes(ext) as usize;
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut payload).expect("payload");
    }
    let _ = opcode;
    payload
}

#[test]
#[ignore = "needs a live Minecraft server (set MENACE_TEST_SERVER)"]
fn browser_transport_streams_the_world_and_carries_chat() {
    let Some(address) = server_address() else {
        eprintln!("MENACE_TEST_SERVER not set — skipping");
        return;
    };

    let bot = Arc::new(
        Bot::connect(BotConfig {
            address,
            username: "Transport".into(),
            ..Default::default()
        })
        .expect("connect to the test server"),
    );

    // Wait for the world to start arriving before serving the browser.
    let started = Instant::now();
    while bot.world().chunk_count() == 0 && started.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(bot.world().chunk_count() > 0, "no chunks arrived");

    let gateway = Gateway::start("127.0.0.1:0", Arc::clone(&bot)).expect("start gateway");
    let port = gateway.port();

    // ---- plain HTTP: the status endpoint
    let mut http = TcpStream::connect(("127.0.0.1", port)).expect("connect http");
    http.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    http.write_all(b"GET /api/status HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut body = String::new();
    http.read_to_string(&mut body).expect("status body");
    assert!(body.contains("200 OK"), "{body}");
    assert!(body.contains("\"position\""), "{body}");

    // ---- WebSocket: handshake, block table, hello, state
    let mut ws = TcpStream::connect(("127.0.0.1", port)).expect("connect ws");
    ws.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    ws.write_all(
        b"GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\n\
          Connection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
          Sec-WebSocket-Version: 13\r\n\r\n",
    )
    .unwrap();
    let mut handshake = Vec::new();
    let mut byte = [0u8; 1];
    while !handshake.ends_with(b"\r\n\r\n") {
        ws.read_exact(&mut byte).expect("handshake");
        handshake.push(byte[0]);
    }
    let handshake = String::from_utf8_lossy(&handshake).to_string();
    assert!(handshake.contains("101"), "{handshake}");

    let mut saw_table = false;
    let mut saw_hello = false;
    let mut saw_state = false;
    let mut saw_chunk = false;
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline && !(saw_table && saw_hello && saw_state && saw_chunk) {
        let frame = read_frame(&mut ws);
        if frame.is_empty() {
            continue;
        }
        match frame[0] {
            0x10 => saw_table = true,
            0x01 => saw_chunk = true,
            b'{' => {
                let text = String::from_utf8_lossy(&frame);
                saw_hello |= text.contains("\"hello\"");
                saw_state |= text.contains("\"state\"");
            }
            _ => {}
        }
    }
    assert!(saw_table, "no block table");
    assert!(saw_hello, "no hello message");
    assert!(saw_state, "no state snapshot");
    assert!(saw_chunk, "no chunk was streamed");

    // ---- chat round trip through the browser socket
    let payload = br#"{"t":"chat","text":"gateway transport test"}"#;
    let mut frame = vec![0x81u8];
    frame.push(0x80 | payload.len() as u8); // masked, short
    frame.extend_from_slice(&[0, 0, 0, 0]); // zero masking key keeps it readable
    frame.extend_from_slice(payload);
    ws.write_all(&frame).unwrap();

    // The gateway owns the bot's event stream (that is how browsers get chat),
    // so watch for the message coming *back* over the socket instead.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut heard = false;
    ws.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
    while Instant::now() < deadline && !heard {
        let Ok(frame) = read_frame_soft(&mut ws) else {
            continue;
        };
        if let Some(text) = frame {
            if text.contains("gateway transport test") {
                println!("echo: {text}");
                heard = true;
            }
        }
    }
    assert!(heard, "the chat message never made it back from the server");
}
