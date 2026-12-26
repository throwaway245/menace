//! Integration tests for the hand-written HTTP server.
//!
//! These need no Minecraft server: they exercise the request parser, the
//! response writer and the routing the gateway builds on top of them.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use menace_gateway::http::{read_request, write_response, HttpServer, Request, Response};

/// Bind an ephemeral port, run the server on a background thread and return its
/// port plus its shutdown flag.
fn serve<F>(handler: F) -> (u16, Arc<AtomicBool>)
where
    F: Fn(TcpStream, Request) + Send + Sync + 'static,
{
    let server = HttpServer::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = server.port;
    let shutdown = server.shutdown_flag();
    let flag = Arc::clone(&shutdown);
    std::thread::spawn(move || server.run(handler));
    (port, flag)
}

fn raw_request(port: u16, request: &str) -> Vec<u8> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    stream.write_all(request.as_bytes()).expect("write");
    stream.flush().expect("flush");
    let mut out = Vec::new();
    let _ = stream.read_to_end(&mut out);
    out
}

fn as_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn parses_a_get_request() {
    let (port, shutdown) = serve(|mut stream, request| {
        let body = format!("{} {}", request.method, request.path);
        let _ = write_response(&mut stream, &Response::text(200, body));
    });

    let response = raw_request(port, "GET /api/status HTTP/1.1\r\nHost: x\r\n\r\n");
    let text = as_text(&response);
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(text.contains("GET /api/status"), "{text}");
    shutdown.store(true, Ordering::SeqCst);
}

#[test]
fn serves_binary_bodies_with_headers() {
    let (port, shutdown) = serve(|mut stream, _request| {
        let body: Vec<u8> = (0..=255u8).collect();
        let response = Response::ok("application/octet-stream", body)
            .with_header("Cache-Control", "no-store");
        let _ = write_response(&mut stream, &response);
    });

    let out = raw_request(port, "GET /x.bin HTTP/1.0\r\n\r\n");
    let head = as_text(&out[..out.len().min(200)]);
    assert!(head.contains("200 OK"), "{head}");
    assert!(head.contains("Content-Length: 256"), "{head}");
    assert!(head.contains("Cache-Control: no-store"), "{head}");
    assert_eq!(
        &out[out.len() - 256..],
        &(0..=255u8).collect::<Vec<_>>()[..],
        "the payload must be transmitted byte for byte"
    );
    shutdown.store(true, Ordering::SeqCst);
}

#[test]
fn websocket_upgrade_is_detected() {
    let (port, shutdown) = serve(|mut stream, request| {
        let body = if request.wants_websocket() {
            "upgrade"
        } else {
            "plain"
        };
        let _ = write_response(&mut stream, &Response::text(200, body));
    });

    let response = as_text(&raw_request(
        port,
        "GET /ws HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
    ));
    assert!(response.contains("upgrade"), "{response}");

    let plain = as_text(&raw_request(port, "GET / HTTP/1.1\r\nHost: x\r\n\r\n"));
    assert!(plain.contains("plain"), "{plain}");
    shutdown.store(true, Ordering::SeqCst);
}

#[test]
fn request_parser_reports_method_path_and_headers() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().expect("accept");
        let _ = conn.write_all(
            b"POST /chat?x=1 HTTP/1.1\r\nHost: h\r\nX-Test: yes\r\nContent-Length: 4\r\n\r\nbody",
        );
        let _ = conn.flush();
        std::thread::sleep(Duration::from_millis(100));
    });

    let mut conn = TcpStream::connect(addr).expect("connect");
    let request = read_request(&mut conn).expect("parse");
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/chat");
    assert_eq!(request.query, "x=1");
    assert_eq!(request.header("x-test"), Some("yes"));
    assert_eq!(request.header("missing"), None);
}
