//! A WebSocket server implementation (RFC 6455) — handshake, framing, ping/pong.
//!
//! Only what the client needs: text/binary messages, masking from the client,
//! close and ping handling, and fragmentation reassembly.

use std::io::Write;
use std::net::TcpStream;

use crate::http::{base64_encode, read_exact_or_eof, Request};

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpCode {
    Continuation = 0x0,
    Text = 0x1,
    Binary = 0x2,
    Close = 0x8,
    Ping = 0x9,
    Pong = 0xA,
}

pub struct WebSocket {
    stream: TcpStream,
    /// partial continuation buffer
    fragment: Vec<u8>,
    fragment_op: Option<OpCode>,
}

impl WebSocket {
    /// Perform the HTTP upgrade handshake on an accepted connection.
    pub fn accept(mut stream: TcpStream, request: &Request) -> std::io::Result<WebSocket> {
        let key = request
            .header("sec-websocket-key")
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing Sec-WebSocket-Key")
            })?
            .to_string();

        use sha1::{Digest, Sha1};
        let mut hasher = Sha1::new();
        hasher.update(key.as_bytes());
        hasher.update(WS_GUID.as_bytes());
        let accept = base64_encode(&hasher.finalize());

        // 101 must not carry a body / content-length header
        let head = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        stream.write_all(head.as_bytes())?;
        stream.flush()?;
        stream.set_nodelay(true).ok();
        // Accepted sockets can inherit the listener's non-blocking mode
        // (Windows); the writer thread and the read timeout below both
        // expect a blocking socket.  Note there is deliberately no short
        // write timeout: a browser legitimately stalls reads while it
        // decodes/meshes a full-world sync, and timing those writes out
        // turned slow syncs into disconnect/reconnect loops.
        let _ = stream.set_nonblocking(false);
        stream.set_read_timeout(Some(std::time::Duration::from_millis(250)))?;
        Ok(WebSocket {
            stream,
            fragment: Vec::new(),
            fragment_op: None,
        })
    }

    /// A second handle on the same socket, for a writer thread.
    pub fn try_clone(&self) -> std::io::Result<WebSocket> {
        Ok(WebSocket {
            stream: self.stream.try_clone()?,
            fragment: Vec::new(),
            fragment_op: None,
        })
    }

    pub fn stream(&self) -> &TcpStream {
        &self.stream
    }

    pub fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> std::io::Result<()> {
        self.stream.set_read_timeout(timeout)
    }

    /// Send a text frame.
    pub fn send_text(&mut self, text: &str) -> std::io::Result<()> {
        self.send_frame(OpCode::Text, text.as_bytes())
    }

    /// Send a binary frame.
    pub fn send_binary(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.send_frame(OpCode::Binary, data)
    }

    pub fn send_pong(&mut self, payload: &[u8]) -> std::io::Result<()> {
        self.send_frame(OpCode::Pong, payload)
    }

    pub fn send_close(&mut self, code: u16, reason: &str) -> std::io::Result<()> {
        let mut payload = code.to_be_bytes().to_vec();
        payload.extend_from_slice(reason.as_bytes());
        self.send_frame(OpCode::Close, &payload)
    }

    fn send_frame(&mut self, op: OpCode, payload: &[u8]) -> std::io::Result<()> {
        let mut header = Vec::with_capacity(10);
        header.push(0x80 | op as u8); // FIN + opcode
        let len = payload.len();
        if len < 126 {
            header.push(len as u8);
        } else if len < 65536 {
            header.push(126);
            header.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            header.push(127);
            header.extend_from_slice(&(len as u64).to_be_bytes());
        }
        // server frames are never masked
        let mut out = Vec::with_capacity(header.len() + payload.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(payload);
        self.stream.write_all(&out)?;
        self.stream.flush()
    }

    /// Read the next application message.  Returns `Ok(None)` when no complete
    /// message is available yet (read timeout) so callers can do other work.
    pub fn read_message(&mut self) -> std::io::Result<Option<Message>> {
        loop {
            let header: [u8; 2];
            match read_exact_or_eof(&mut self.stream, 2) {
                Ok(Some(h)) => header = [h[0], h[1]],
                Ok(None) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "client closed the socket",
                    ))
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    return Ok(None)
                }
                Err(e) => return Err(e),
            }

            let fin = header[0] & 0x80 != 0;
            let opcode = header[0] & 0x0F;
            let masked = header[1] & 0x80 != 0;
            let mut len = (header[1] & 0x7F) as usize;

            if len == 126 {
                let ext = read_exact_or_eof(&mut self.stream, 2)?
                    .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof"))?;
                len = u16::from_be_bytes([ext[0], ext[1]]) as usize;
            } else if len == 127 {
                let ext = read_exact_or_eof(&mut self.stream, 8)?
                    .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof"))?;
                let mut bytes = [0u8; 8];
                bytes.copy_from_slice(&ext);
                len = u64::from_be_bytes(bytes) as usize;
            }
            if len > 64 * 1024 * 1024 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "frame too large",
                ));
            }

            let mask = if masked {
                let key = read_exact_or_eof(&mut self.stream, 4)?
                    .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof"))?;
                [key[0], key[1], key[2], key[3]]
            } else {
                [0, 0, 0, 0]
            };

            let mut payload = read_exact_or_eof(&mut self.stream, len)?
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof"))?;
            if masked {
                for (i, byte) in payload.iter_mut().enumerate() {
                    *byte ^= mask[i % 4];
                }
            }

            match opcode {
                0x0 => {
                    // continuation
                    self.fragment.extend_from_slice(&payload);
                    if !fin {
                        continue;
                    }
                    let data = std::mem::take(&mut self.fragment);
                    let op = self.fragment_op.take().unwrap_or(OpCode::Text);
                    return Ok(Some(Message {
                        opcode: op,
                        data,
                    }));
                }
                0x1 | 0x2 => {
                    if !fin {
                        self.fragment = payload;
                        self.fragment_op = Some(if opcode == 0x1 {
                            OpCode::Text
                        } else {
                            OpCode::Binary
                        });
                        continue;
                    }
                    return Ok(Some(Message {
                        opcode: if opcode == 0x1 {
                            OpCode::Text
                        } else {
                            OpCode::Binary
                        },
                        data: payload,
                    }));
                }
                0x8 => {
                    let _ = self.send_close(1000, "bye");
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionAborted,
                        "client closed",
                    ));
                }
                0x9 => {
                    self.send_pong(&payload)?;
                    continue;
                }
                0xA => continue,
                _ => continue,
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct Message {
    pub opcode: OpCode,
    pub data: Vec<u8>,
}

impl Message {
    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.data).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_key_matches_rfc_example() {
        // RFC 6455 §1.3 example
        use sha1::{Digest, Sha1};
        let mut h = Sha1::new();
        h.update(b"dGhlIHNhbXBsZSBub25jZQ==258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        assert_eq!(base64_encode(&h.finalize()), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }
}
