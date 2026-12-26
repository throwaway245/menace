//! Byte-level readers and writers for the Minecraft protocol data types.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtoError(pub String);

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "protocol error: {}", self.0)
    }
}

impl std::error::Error for ProtoError {}

impl From<std::io::Error> for ProtoError {
    fn from(e: std::io::Error) -> Self {
        ProtoError(e.to_string())
    }
}

impl From<menace_nbt::NbtError> for ProtoError {
    fn from(e: menace_nbt::NbtError) -> Self {
        ProtoError(e.0)
    }
}

impl From<std::string::FromUtf8Error> for ProtoError {
    fn from(e: std::string::FromUtf8Error) -> Self {
        ProtoError(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, ProtoError>;

pub fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(ProtoError(msg.into()))
}

pub const MAX_STRING_CHARS: usize = 32767;

/// A cursor over a byte slice carrying Minecraft's primitive encodings.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Reader<'a> {
        Reader { buf, pos: 0 }
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Move the read cursor; used by the chunk decoder to back out of a
    /// best-effort parse without failing the whole packet.
    pub fn seek(&mut self, pos: usize) {
        self.pos = pos.min(self.buf.len());
    }

    pub fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    /// Look at the remaining bytes without consuming them.
    pub fn peek(&self) -> &'a [u8] {
        &self.buf[self.pos..]
    }

    pub fn rest(&mut self) -> &'a [u8] {
        let s = &self.buf[self.pos..];
        self.pos = self.buf.len();
        s
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.remaining() < n {
            return err(format!(
                "unexpected end of packet: wanted {n} bytes, {} left",
                self.remaining()
            ));
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn i8(&mut self) -> Result<i8> {
        Ok(self.u8()? as i8)
    }

    pub fn bool(&mut self) -> Result<bool> {
        Ok(self.u8()? != 0)
    }

    pub fn u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    pub fn i16(&mut self) -> Result<i16> {
        Ok(self.u16()? as i16)
    }

    pub fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }

    pub fn u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        Ok(u64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub fn i64(&mut self) -> Result<i64> {
        Ok(self.u64()? as i64)
    }

    pub fn u128(&mut self) -> Result<u128> {
        let b = self.take(16)?;
        let mut a = [0u8; 16];
        a.copy_from_slice(b);
        Ok(u128::from_be_bytes(a))
    }

    pub fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }

    pub fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.u64()?))
    }

    /// VarInt: 7 bits per byte, little endian groups, max 5 bytes.
    pub fn varint(&mut self) -> Result<i32> {
        let mut value: u32 = 0;
        let mut shift = 0;
        loop {
            let byte = self.u8()?;
            value |= ((byte & 0x7F) as u32) << shift;
            if byte & 0x80 == 0 {
                return Ok(value as i32);
            }
            shift += 7;
            if shift >= 35 {
                return err("varint is too long");
            }
        }
    }

    /// VarLong: same encoding with 10 bytes max.
    pub fn varlong(&mut self) -> Result<i64> {
        let mut value: u64 = 0;
        let mut shift = 0;
        loop {
            let byte = self.u8()?;
            value |= ((byte & 0x7F) as u64) << shift;
            if byte & 0x80 == 0 {
                return Ok(value as i64);
            }
            shift += 7;
            if shift >= 70 {
                return err("varlong is too long");
            }
        }
    }

    pub fn string(&mut self) -> Result<String> {
        let len = self.varint()?;
        if len < 0 || len as usize > MAX_STRING_CHARS * 4 {
            return err(format!("implausible string length {len}"));
        }
        let bytes = self.take(len as usize)?;
        Ok(String::from_utf8(bytes.to_vec())?)
    }

    /// An identifier, i.e. a namespaced string.
    pub fn identifier(&mut self) -> Result<String> {
        self.string()
    }

    /// A block position: 26 bit x, 12 bit y, 26 bit z packed in an i64.
    pub fn position(&mut self) -> Result<(i32, i32, i32)> {
        let v = self.u64()? as i64;
        // x and z are 26 bit, y is 12 bit, all two's complement
        let x = (v >> 38) as i32;
        let y = ((v << 52) >> 52) as i32;
        let z = ((v << 26) >> 38) as i32;
        Ok((x, y, z))
    }

    /// Rotation stored as a full turn over 256 values.
    pub fn angle(&mut self) -> Result<f32> {
        Ok(self.u8()? as f32 * 360.0 / 256.0)
    }

    /// Fixed point number with `bits` fractional bits.
    pub fn fixed_point(&mut self, bits: u32) -> Result<f64> {
        Ok(self.i32()? as f64 / (1 << bits) as f64)
    }
}

/// Growable writer with the same primitive encodings.
#[derive(Default, Clone)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Writer {
        Writer { buf: Vec::new() }
    }

    pub fn with_capacity(n: usize) -> Writer {
        Writer {
            buf: Vec::with_capacity(n),
        }
    }

    pub fn into_inner(self) -> Vec<u8> {
        self.buf
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.buf.push(v);
        self
    }

    pub fn i8(&mut self, v: i8) -> &mut Self {
        self.buf.push(v as u8);
        self
    }

    pub fn bool(&mut self, v: bool) -> &mut Self {
        self.buf.push(v as u8);
        self
    }

    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn i16(&mut self, v: i16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn i64(&mut self, v: i64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn u128(&mut self, v: u128) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn f32(&mut self, v: f32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_bits().to_be_bytes());
        self
    }

    pub fn f64(&mut self, v: f64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_bits().to_be_bytes());
        self
    }

    pub fn varint(&mut self, value: i32) -> &mut Self {
        let mut v = value as u32;
        loop {
            if v & !0x7F == 0 {
                self.buf.push(v as u8);
                return self;
            }
            self.buf.push(((v & 0x7F) | 0x80) as u8);
            v >>= 7;
        }
    }

    pub fn varlong(&mut self, value: i64) -> &mut Self {
        let mut v = value as u64;
        loop {
            if v & !0x7F == 0 {
                self.buf.push(v as u8);
                return self;
            }
            self.buf.push(((v & 0x7F) | 0x80) as u8);
            v >>= 7;
        }
    }

    pub fn bytes(&mut self, data: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(data);
        self
    }

    pub fn byte_array(&mut self, data: &[u8]) -> &mut Self {
        self.varint(data.len() as i32);
        self.bytes(data)
    }

    pub fn string(&mut self, s: &str) -> &mut Self {
        self.varint(s.len() as i32);
        self.bytes(s.as_bytes())
    }

    pub fn identifier(&mut self, s: &str) -> &mut Self {
        self.string(s)
    }

    pub fn position(&mut self, x: i32, y: i32, z: i32) -> &mut Self {
        let v = (((x as i64) & 0x3FF_FFFF) << 38)
            | (((z as i64) & 0x3FF_FFFF) << 12)
            | ((y as i64) & 0xFFF);
        self.i64(v)
    }

    pub fn angle(&mut self, degrees: f32) -> &mut Self {
        let wrapped = degrees.rem_euclid(360.0);
        let v = (wrapped * 256.0 / 360.0).round() as u8;
        self.u8(v)
    }
}

/// Convenience: encode a varint into a fresh Vec (used for length prefixes).
pub fn varint_bytes(value: i32) -> Vec<u8> {
    let mut w = Writer::with_capacity(5);
    w.varint(value);
    w.into_inner()
}

/// Read a varint from a byte slice, returning the value and bytes consumed.
pub fn read_varint(buf: &[u8]) -> Result<(i32, usize)> {
    let mut r = Reader::new(buf);
    let v = r.varint()?;
    Ok((v, r.pos()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_matches_vanilla_examples() {
        // The classic table from the protocol documentation.
        for (value, bytes) in [
            (0i32, vec![0x00u8]),
            (1, vec![0x01]),
            (2, vec![0x02]),
            (127, vec![0x7f]),
            (128, vec![0x80, 0x01]),
            (255, vec![0xff, 0x01]),
            (2097151, vec![0xff, 0xff, 0x7f]),
            (2147483647, vec![0xff, 0xff, 0xff, 0xff, 0x07]),
            (-1, vec![0xff, 0xff, 0xff, 0xff, 0x0f]),
            (-2147483648, vec![0x80, 0x80, 0x80, 0x80, 0x08]),
        ] {
            let mut w = Writer::new();
            w.varint(value);
            assert_eq!(w.buf, bytes, "encoding {value}");
            let (decoded, used) = read_varint(&bytes).unwrap();
            assert_eq!(decoded, value);
            assert_eq!(used, bytes.len());
        }
    }

    #[test]
    fn position_roundtrip() {
        let mut w = Writer::new();
        w.position(1234, -60, -5678);
        let mut r = Reader::new(&w.buf);
        assert_eq!(r.position().unwrap(), (1234, -60, -5678));
    }

    #[test]
    fn strings_and_uuids() {
        let mut w = Writer::new();
        w.string("héllo wörld").varint(-7).f64(1.5);
        let mut r = Reader::new(&w.buf);
        assert_eq!(r.string().unwrap(), "héllo wörld");
        assert_eq!(r.varint().unwrap(), -7);
        assert_eq!(r.f64().unwrap(), 1.5);
    }
}
