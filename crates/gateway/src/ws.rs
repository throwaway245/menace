//! A WebSocket server implementation (RFC 6455) — handshake, framing, ping/pong.
//!
//! Only what the client needs: text/binary messages, masking from the client,
//! close and ping handling, and fragmentation reassembly.

use std::io::{Read, Write};
use std::net::TcpStream;

use crate::http::{base64_encode, Request};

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
    /// Bytes read from the socket but not yet consumed as a complete
    /// frame.  Frames can be split across reads (and across read
    /// timeouts — a timeout returns Ok(None) with the partial frame
    /// retained here instead of discarding the bytes already read,
    /// which used to corrupt the stream permanently).
    inbox: Vec<u8>,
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
            inbox: Vec::new(),
        })
    }

    /// A second handle on the same socket, for a writer thread.
    pub fn try_clone(&self) -> std::io::Result<WebSocket> {
        Ok(WebSocket {
            stream: self.stream.try_clone()?,
            fragment: Vec::new(),
            fragment_op: None,
            inbox: Vec::new(),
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

    /// Top up the inbox from the socket.  Ok(true) = bytes arrived,
    /// Ok(false) = read timeout with nothing (yet) to show for it.
    fn fill_inbox(&mut self) -> std::io::Result<bool> {
        let mut buf = [0u8; 16 * 1024];
        match self.stream.read(&mut buf) {
            Ok(0) => Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "client closed the socket",
            )),
            Ok(n) => {
                self.inbox.extend_from_slice(&buf[..n]);
                Ok(true)
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// Read the next application message.  Returns `Ok(None)` when no
    /// complete message is available yet (read timeout) so callers can
    /// do other work; any partial frame stays buffered in `inbox` and
    /// is resumed on the next call, however the bytes were segmented.
    pub fn read_message(&mut self) -> std::io::Result<Option<Message>> {
        loop {
            if self.inbox.len() < 2 {
                if !self.fill_inbox()? {
                    return Ok(None);
                }
                continue;
            }
            let b0 = self.inbox[0];
            let b1 = self.inbox[1];
            let fin = b0 & 0x80 != 0;
            let opcode = b0 & 0x0F;
            let masked = b1 & 0x80 != 0;
            let mut offset = 2usize;
            let mut len = (b1 & 0x7F) as u64;
            if len == 126 {
                if self.inbox.len() < offset + 2 {
                    if !self.fill_inbox()? {
                        return Ok(None);
                    }
                    continue;
                }
                len = u16::from_be_bytes([self.inbox[offset], self.inbox[offset + 1]]) as u64;
                offset += 2;
            } else if len == 127 {
                if self.inbox.len() < offset + 8 {
                    if !self.fill_inbox()? {
                        return Ok(None);
                    }
                    continue;
                }
                let mut bytes = [0u8; 8];
                bytes.copy_from_slice(&self.inbox[offset..offset + 8]);
                len = u64::from_be_bytes(bytes);
                offset += 8;
            }
            if len > 64 * 1024 * 1024 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "frame too large",
                ));
            }
            let len = len as usize;
            if masked && self.inbox.len() < offset + 4 {
                if !self.fill_inbox()? {
                    return Ok(None);
                }
                continue;
            }
            let mask = if masked {
                let m = [
                    self.inbox[offset],
                    self.inbox[offset + 1],
                    self.inbox[offset + 2],
                    self.inbox[offset + 3],
                ];
                offset += 4;
                m
            } else {
                [0, 0, 0, 0]
            };
            if self.inbox.len() < offset + len {
                if !self.fill_inbox()? {
                    return Ok(None);
                }
                continue;
            }
            let mut payload: Vec<u8> = self.inbox.drain(..offset + len).skip(offset).collect();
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
    fn fragmented_frames_survive_read_timeouts() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::time::Duration;

        fn masked_text(payload: &[u8]) -> Vec<u8> {
            let mask = [1u8, 2, 3, 4];
            let mut frame = vec![0x81u8, 0x80 | payload.len() as u8];
            frame.extend_from_slice(&mask);
            for (i, b) in payload.iter().enumerate() {
                frame.push(b ^ mask[i % 4]);
            }
            frame
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_millis(50)))
                .unwrap();
            let mut ws = WebSocket {
                stream,
                fragment: Vec::new(),
                fragment_op: None,
                inbox: Vec::new(),
            };
            let mut got = Vec::new();
            for _ in 0..400 {
                match ws.read_message().unwrap() {
                    Some(m) => {
                        got.push(String::from_utf8(m.data).unwrap());
                        if got.len() == 2 {
                            break;
                        }
                    }
                    None => {}
                }
            }
            got
        });

        let mut client = std::net::TcpStream::connect(addr).unwrap();
        let f1 = masked_text(b"hello");
        // Drip the first frame in pieces, each gap longer than the
        // server's 50ms read timeout: the old parser discarded the
        // partial header on timeout and desynced the whole stream.
        client.write_all(&f1[..1]).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        client.write_all(&f1[1..4]).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        client.write_all(&f1[4..]).unwrap();
        client
            .write_all(&masked_text(b"world!"))
            .unwrap();
        assert_eq!(server.join().unwrap(), vec!["hello".to_string(), "world!".to_string()]);
    }

    #[test]
    fn accept_key_matches_rfc_example() {
        // RFC 6455 §1.3 example
        use sha1::{Digest, Sha1};
        let mut h = Sha1::new();
        h.update(b"dGhlIHNhbXBsZSBub25jZQ==258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        assert_eq!(base64_encode(&h.finalize()), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }
}
