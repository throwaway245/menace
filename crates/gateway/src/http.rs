//! A very small HTTP/1.1 server: enough to serve the bundled client and to
//! upgrade a connection to a WebSocket.
//!
//! No frameworks — just `TcpListener`, a request parser and hand-rolled
//! responses, which keeps the dependency list at zero for this crate (only
//! `sha1` is used, for the WebSocket accept key).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn wants_websocket(&self) -> bool {
        self.header("upgrade")
            .map(|v| v.eq_ignore_ascii_case("websocket"))
            .unwrap_or(false)
    }
}

pub struct Response {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    pub extra_headers: Vec<(String, String)>,
}

impl Response {
    pub fn ok(content_type: &str, body: impl Into<Vec<u8>>) -> Response {
        Response {
            status: 200,
            content_type: content_type.to_string(),
            body: body.into(),
            extra_headers: Vec::new(),
        }
    }

    pub fn text(status: u16, body: impl Into<String>) -> Response {
        Response {
            status,
            content_type: "text/plain; charset=utf-8".into(),
            body: body.into().into_bytes(),
            extra_headers: Vec::new(),
        }
    }

    pub fn json(body: impl Into<String>) -> Response {
        Response::ok("application/json", body.into())
    }

    pub fn not_found() -> Response {
        Response::text(404, "not found")
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Response {
        self.extra_headers.push((name.to_string(), value.to_string()));
        self
    }
}

/// Limits that keep a hostile or buggy client from exhausting gateway memory
/// by flooding header lines or a huge request line.
const MAX_REQUEST_LINE: usize = 8 * 1024;
const MAX_HEADERS: usize = 128;
const MAX_HEADER_LINE: usize = 4 * 1024;
const MAX_HEADERS_TOTAL: usize = 32 * 1024;

fn status_error(kind: std::io::ErrorKind, message: impl Into<String>) -> std::io::Error {
    std::io::Error::new(kind, message.into())
}

/// Read one header line byte-by-byte.  Deliberately unbuffered: a
/// buffered reader slurps past the header terminator, and for a
/// WebSocket upgrade those extra bytes are already frames — dropping
/// them desyncs the connection before it starts.  Headers here are
/// capped at 32KB total, so the syscall-per-byte cost is noise.
fn read_header_line(stream: &mut TcpStream, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                buf.push(byte[0]);
                if byte[0] == b'\n' || buf.len() >= limit {
                    break;
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(buf)
}

pub fn read_request(stream: &mut TcpStream) -> std::io::Result<Request> {
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    let line_bytes = read_header_line(stream, MAX_REQUEST_LINE);
    let line_bytes = line_bytes?;
    if line_bytes.is_empty() {
        return Err(status_error(std::io::ErrorKind::UnexpectedEof, "empty request"));
    }
    let line = String::from_utf8_lossy(&line_bytes).into_owned();
    if line.len() > MAX_REQUEST_LINE {
        return Err(status_error(std::io::ErrorKind::InvalidData, "request line too long"));
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };

    let mut headers = Vec::new();
    let mut total = 0usize;
    loop {
        let header_bytes = read_header_line(stream, MAX_HEADER_LINE)?;
        if header_bytes.is_empty() {
            break;
        }
        let header = String::from_utf8_lossy(&header_bytes).into_owned();
        total += header.len();
        if header.len() > MAX_HEADER_LINE || total > MAX_HEADERS_TOTAL {
            return Err(status_error(std::io::ErrorKind::InvalidData, "headers too large"));
        }
        if headers.len() >= MAX_HEADERS {
            return Err(status_error(std::io::ErrorKind::InvalidData, "too many headers"));
        }
        let trimmed = header.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    Ok(Request {
        method,
        path,
        query,
        headers,
    })
}

pub fn write_response(stream: &mut TcpStream, response: &Response) -> std::io::Result<()> {
    let reason = match response.status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        426 => "Upgrade Required",
        500 => "Internal Server Error",
        _ => "Unknown",
    };
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n",
        response.status,
        reason,
        response.content_type,
        response.body.len()
    );
    for (name, value) in &response.extra_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&response.body)?;
    stream.flush()
}

/// A listener plus the number of connections served so far.
pub struct HttpServer {
    listener: TcpListener,
    pub port: u16,
    shutdown: Arc<AtomicBool>,
    pub requests: Arc<AtomicU64>,
}

impl HttpServer {
    pub fn bind(addr: &str) -> std::io::Result<HttpServer> {
        let listener = TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        Ok(HttpServer {
            listener,
            port,
            shutdown: Arc::new(AtomicBool::new(false)),
            requests: Arc::new(AtomicU64::new(0)),
        })
    }

    pub fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shutdown)
    }

    /// Accept connections forever, handing each to `handler` on its own thread.
    pub fn run<F>(&self, handler: F)
    where
        F: Fn(TcpStream, Request) + Send + Sync + 'static,
    {
        let handler = Arc::new(handler);
        while !self.shutdown.load(Ordering::SeqCst) {
            match self.listener.accept() {
                Ok((stream, _peer)) => {
                    self.requests.fetch_add(1, Ordering::SeqCst);
                    let handler = Arc::clone(&handler);
                    std::thread::spawn(move || {
                        let mut stream = stream;
                        match read_request(&mut stream) {
                            Ok(request) => handler(stream, request),
                            Err(e) => {
                                let _ = write_response(
                                    &mut stream,
                                    &Response::text(400, format!("bad request: {e}")),
                                );
                            }
                        }
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(_) => break,
            }
        }
    }

    pub fn stop(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }
}

/// Minimal base64 for the WebSocket handshake.
pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(triple >> 18) as usize & 63] as char);
        out.push(TABLE[(triple >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[triple as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Read exactly `n` bytes from a stream, or return `None` at EOF.
pub fn read_exact_or_eof(stream: &mut TcpStream, n: usize) -> std::io::Result<Option<Vec<u8>>> {
    let mut buf = vec![0u8; n];
    let mut read = 0;
    while read < n {
        match stream.read(&mut buf[read..]) {
            Ok(0) => {
                return if read == 0 {
                    Ok(None)
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "short read",
                    ))
                }
            }
            Ok(k) => read += k,
            Err(e) => return Err(e),
        }
    }
    Ok(Some(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        // padding across all three remainders
        assert_eq!(base64_encode(&[0xff, 0x00, 0x7f, 0x42]), "/wB/Qg==");
    }
}
