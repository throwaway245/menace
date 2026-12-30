//! TCP connection handling: packet framing, zlib compression and stream
//! encryption.
//!
//! Wire format (after handshake):
//!
//! ```text
//!   without compression:   [VarInt length][VarInt packet id][data]
//!   with compression:      [VarInt length][VarInt data length][data]
//!     where data length == 0 means "the rest is the uncompressed body",
//!     otherwise the rest is a zlib compressed body of that many bytes.
//! ```
//!
//! `length` counts everything after itself.  When encryption is active the
//! *entire* frame — length prefix included — is AES-128-CFB8 encrypted, which
//! is why decryption happens on raw socket bytes.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::buf::{err, ProtoError, Result, Writer};
use crate::crypt::Cfb8;

pub const MAX_PACKET_SIZE: usize = 2 * 1024 * 1024;

pub struct Connection {
    stream: TcpStream,
    /// decrypted bytes that have been read from the socket but not consumed
    pending: Vec<u8>,
    compression_threshold: Option<usize>,
    /// CFB8 direction ciphers.  The outgoing and incoming streams evolve
    /// independently, so each side gets its own register.
    cipher_tx: Option<Cfb8>,
    cipher_rx: Option<Cfb8>,
    pub bytes_read: u64,
    pub bytes_written: u64,
}

impl Connection {
    pub fn connect<A: ToSocketAddrs>(addr: A, timeout: Duration) -> Result<Connection> {
        let stream = TcpStream::connect_timeout(&first_addr(addr)?, timeout)?;
        stream.set_nodelay(true).ok();
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        stream.set_write_timeout(Some(Duration::from_secs(30)))?;
        Ok(Connection {
            stream,
            pending: Vec::with_capacity(8192),
            compression_threshold: None,
            cipher_tx: None,
            cipher_rx: None,
            bytes_read: 0,
            bytes_written: 0,
        })
    }

    pub fn peer_addr(&self) -> Option<std::net::SocketAddr> {
        self.stream.peer_addr().ok()
    }

    pub fn set_read_timeout(&self, t: Option<Duration>) -> Result<()> {
        Ok(self.stream.set_read_timeout(t)?)
    }

    pub fn set_compression(&mut self, threshold: i32) {
        // A negative threshold disables compression entirely.
        self.compression_threshold = if threshold < 0 {
            None
        } else {
            Some(threshold as usize)
        };
    }

    pub fn compression(&self) -> Option<usize> {
        self.compression_threshold
    }

    pub fn enable_encryption(&mut self, secret: &[u8; 16]) {
        self.cipher_tx = Some(Cfb8::new(secret));
        self.cipher_rx = Some(Cfb8::new(secret));
    }

    pub fn is_encrypted(&self) -> bool {
        self.cipher_rx.is_some()
    }

    pub fn shutdown(&self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    /// Read one packet; returns its body (packet id + payload).
    pub fn read_packet(&mut self) -> Result<Vec<u8>> {
        loop {
            if let Some(packet) = self.try_take_packet()? {
                return Ok(packet);
            }
            let mut tmp = [0u8; 16384];
            let n = match self.stream.read(&mut tmp) {
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                    return Err(ProtoError("read timed out".into()))
                }
                // A signal (SIGCHLD from a helper process, a terminal resize…)
                // can interrupt the syscall; that is not a connection error.
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(ProtoError(e.to_string())),
            };
            if n == 0 {
                return Err(ProtoError("connection closed by server".into()));
            }
            self.bytes_read += n as u64;
            let mut chunk = tmp[..n].to_vec();
            if let Some(cipher) = self.cipher_rx.as_mut() {
                cipher.decrypt(&mut chunk);
            }
            self.pending.extend_from_slice(&chunk);
        }
    }

    fn try_take_packet(&mut self) -> Result<Option<Vec<u8>>> {
        let (frame_len, prefix_len) = match read_varint_soft(&self.pending) {
            Some(v) => v,
            None => return Ok(None),
        };
        if frame_len < 0 || frame_len as usize > MAX_PACKET_SIZE {
            return err(format!("implausible packet length {frame_len}"));
        }
        let frame_len = frame_len as usize;
        if self.pending.len() < prefix_len + frame_len {
            return Ok(None);
        }
        let frame = self.pending[prefix_len..prefix_len + frame_len].to_vec();
        self.pending.drain(..prefix_len + frame_len);

        match self.compression_threshold {
            None => Ok(Some(frame)),
            Some(_) => {
                let mut r = crate::buf::Reader::new(&frame);
                let data_len = r.varint()?;
                if data_len == 0 {
                    Ok(Some(r.rest().to_vec()))
                } else {
                    if data_len < 0 || data_len as usize > MAX_PACKET_SIZE {
                        return err(format!("implausible uncompressed length {data_len}"));
                    }
                    let compressed = r.rest();
                    let mut out = Vec::with_capacity(data_len as usize);
                    let mut d = flate2::read::ZlibDecoder::new(compressed);
                    d.read_to_end(&mut out)
                        .map_err(|e| ProtoError(format!("zlib error: {e}")))?;
                    if out.len() != data_len as usize {
                        return err(format!(
                            "zlib length mismatch: header {data_len}, got {}",
                            out.len()
                        ));
                    }
                    Ok(Some(out))
                }
            }
        }
    }

    /// Write a packet: `id` plus the already-encoded payload.
    pub fn write_packet(&mut self, id: i32, payload: &[u8]) -> Result<()> {
        if std::env::var_os("MENACE_TRACE").is_some() {
            eprintln!("[tx] -> 0x{id:02X} ({} bytes)", payload.len() + 1);
        }
        let mut body = Writer::with_capacity(payload.len() + 8);
        body.varint(id);
        body.bytes(payload);
        let body = body.into_inner();

        let mut frame = Writer::with_capacity(body.len() + 8);
        match self.compression_threshold {
            None => {
                frame.varint(body.len() as i32);
                frame.bytes(&body);
            }
            Some(threshold) => {
                if body.len() >= threshold {
                    let mut encoder = flate2::write::ZlibEncoder::new(
                        Vec::new(),
                        flate2::Compression::new(6),
                    );
                    encoder
                        .write_all(&body)
                        .map_err(|e| ProtoError(format!("zlib error: {e}")))?;
                    let compressed = encoder
                        .finish()
                        .map_err(|e| ProtoError(format!("zlib error: {e}")))?;
                    frame.varint(compressed.len() as i32 + varint_len(body.len() as i32));
                    frame.varint(body.len() as i32);
                    frame.bytes(&compressed);
                } else {
                    frame.varint((body.len() + 1) as i32);
                    frame.varint(0);
                    frame.bytes(&body);
                }
            }
        }
        let mut out = frame.into_inner();
        if let Some(cipher) = self.cipher_tx.as_mut() {
            cipher.encrypt(&mut out);
        }
        let mut written = 0;
        while written < out.len() {
            match self.stream.write(&out[written..]) {
                Ok(0) => return Err(ProtoError("write failed: connection closed".into())),
                Ok(n) => written += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(ProtoError(format!("write failed: {e}"))),
            }
        }
        self.stream.flush().ok();
        self.bytes_written += out.len() as u64;
        Ok(())
    }

    /// Convenience for writing a packet whose payload is built by a closure.
    pub fn write_with<F: FnOnce(&mut Writer)>(&mut self, id: i32, build: F) -> Result<()> {
        let mut w = Writer::new();
        build(&mut w);
        self.write_packet(id, &w.into_inner())
    }
}

fn first_addr<A: ToSocketAddrs>(addr: A) -> Result<std::net::SocketAddr> {
    let mut iter = addr
        .to_socket_addrs()
        .map_err(|e| ProtoError(format!("resolve failed: {e}")))?;
    iter.next()
        .ok_or_else(|| ProtoError("address resolved to nothing".into()))
}

pub fn varint_len(value: i32) -> i32 {
    if value < 0 {
        return 5;
    }
    let mut n = 1;
    let mut v = value as u32;
    while v & !0x7F != 0 {
        v >>= 7;
        n += 1;
    }
    n
}

fn read_varint_soft(buf: &[u8]) -> Option<(i32, usize)> {
    let mut value: u32 = 0;
    let mut shift = 0;
    for (i, &byte) in buf.iter().enumerate() {
        value |= ((byte & 0x7F) as u32) << shift;
        if byte & 0x80 == 0 {
            return Some((value as i32, i + 1));
        }
        shift += 7;
        if shift >= 35 {
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_len_matches_encoding() {
        for v in [0i32, 1, 127, 128, 255, 2097151, 2147483647, -1] {
            let mut w = Writer::new();
            w.varint(v);
            assert_eq!(varint_len(v) as usize, w.len(), "value {v}");
        }
    }

    #[test]
    fn soft_varint_needs_more_bytes() {
        assert_eq!(read_varint_soft(&[0x80]), None);
        assert_eq!(read_varint_soft(&[0x80, 0x01]), Some((128, 2)));
    }
}
