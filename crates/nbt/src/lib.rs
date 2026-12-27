//! NBT — Minecraft's "Named Binary Tag" format — implemented from scratch.
//!
//! We need it for the registry codec that arrives in the Join Game packet
//! (dimension types + biomes) and for the occasional block-entity payload.
//!
//! Only the pieces the client actually consumes are implemented: full decoding,
//! full encoding, and a couple of convenience accessors.  File-format specifics
//! (gzip/GZIP framing) belong to whoever opens the file.
#![forbid(unsafe_code)]


use std::collections::BTreeMap;
use std::fmt;

pub const TAG_END: u8 = 0;
pub const TAG_BYTE: u8 = 1;
pub const TAG_SHORT: u8 = 2;
pub const TAG_INT: u8 = 3;
pub const TAG_LONG: u8 = 4;
pub const TAG_FLOAT: u8 = 5;
pub const TAG_DOUBLE: u8 = 6;
pub const TAG_BYTE_ARRAY: u8 = 7;
pub const TAG_STRING: u8 = 8;
pub const TAG_LIST: u8 = 9;
pub const TAG_COMPOUND: u8 = 10;
pub const TAG_INT_ARRAY: u8 = 11;
pub const TAG_LONG_ARRAY: u8 = 12;

#[derive(Clone, Debug, PartialEq)]
pub enum Tag {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    ByteArray(Vec<u8>),
    String(String),
    List(Vec<Tag>),
    Compound(BTreeMap<String, Tag>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct NbtError(pub String);

impl fmt::Display for NbtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "nbt: {}", self.0)
    }
}

impl std::error::Error for NbtError {}

type Result<T> = std::result::Result<T, NbtError>;

fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(NbtError(msg.into()))
}

impl Tag {
    pub fn get(&self, key: &str) -> Option<&Tag> {
        match self {
            Tag::Compound(m) => m.get(key),
            _ => None,
        }
    }

    /// Follow a `a/b/c` path.  Numeric steps index into lists, so
    /// `"entities/0/id"` works the way it reads.
    pub fn path(&self, path: &str) -> Option<&Tag> {
        let mut cur = self;
        for step in path.split('/') {
            cur = match cur.get(step) {
                Some(tag) => tag,
                None => {
                    let index: usize = step.parse().ok()?;
                    match cur {
                        Tag::List(items) => items.get(index)?,
                        _ => return None,
                    }
                }
            };
        }
        Some(cur)
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Tag::Byte(v) => Some(*v as i64),
            Tag::Short(v) => Some(*v as i64),
            Tag::Int(v) => Some(*v as i64),
            Tag::Long(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Tag::Float(v) => Some(*v as f64),
            Tag::Double(v) => Some(*v),
            other => other.as_i64().map(|v| v as f64),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Tag::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&Vec<Tag>> {
        match self {
            Tag::List(l) => Some(l),
            _ => None,
        }
    }

    pub fn as_compound(&self) -> Option<&BTreeMap<String, Tag>> {
        match self {
            Tag::Compound(m) => Some(m),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        self.as_i64().map(|v| v != 0)
    }
}

// ---------------------------------------------------------------------------
// decoding
// ---------------------------------------------------------------------------

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn need(&self, n: usize) -> Result<()> {
        if self.pos + n > self.buf.len() {
            err(format!(
                "unexpected end of nbt (need {} more bytes at {})",
                n, self.pos
            ))
        } else {
            Ok(())
        }
    }

    fn u8(&mut self) -> Result<u8> {
        self.need(1)?;
        let v = self.buf[self.pos];
        self.pos += 1;
        Ok(v)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        self.need(n)?;
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn i16(&mut self) -> Result<i16> {
        let b = self.take(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    fn i32(&mut self) -> Result<i32> {
        let b = self.take(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn i64(&mut self) -> Result<i64> {
        let b = self.take(8)?;
        Ok(i64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn string(&mut self) -> Result<String> {
        let len = self.i16()?;
        if len < 0 {
            return err("negative string length");
        }
        let bytes = self.take(len as usize)?;
        String::from_utf8(bytes.to_vec()).map_err(|e| NbtError(e.to_string()))
    }

    fn payload(&mut self, tag: u8, depth: usize) -> Result<Tag> {
        if depth > 512 {
            return err("nbt nested too deeply");
        }
        Ok(match tag {
            TAG_BYTE => Tag::Byte(self.u8()? as i8),
            TAG_SHORT => Tag::Short(self.i16()?),
            TAG_INT => Tag::Int(self.i32()?),
            TAG_LONG => Tag::Long(self.i64()?),
            TAG_FLOAT => Tag::Float(f32::from_bits(self.i32()? as u32)),
            TAG_DOUBLE => Tag::Double(f64::from_bits(self.i64()? as u64)),
            TAG_BYTE_ARRAY => {
                let len = self.i32()?;
                if len < 0 {
                    return err("negative array length");
                }
                Tag::ByteArray(self.take(len as usize)?.to_vec())
            }
            TAG_STRING => Tag::String(self.string()?),
            TAG_LIST => {
                let elem = self.u8()?;
                let len = self.i32()?;
                if len < 0 {
                    return err("negative list length");
                }
                let mut items = Vec::with_capacity((len as usize).min(4096));
                for _ in 0..len {
                    items.push(self.payload(elem, depth + 1)?);
                }
                Tag::List(items)
            }
            TAG_COMPOUND => {
                let mut map = BTreeMap::new();
                loop {
                    let t = self.u8()?;
                    if t == TAG_END {
                        break;
                    }
                    let name = self.string()?;
                    let value = self.payload(t, depth + 1)?;
                    map.insert(name, value);
                }
                Tag::Compound(map)
            }
            TAG_INT_ARRAY => {
                let len = self.i32()?;
                if len < 0 {
                    return err("negative array length");
                }
                let mut v = Vec::with_capacity((len as usize).min(65536));
                for _ in 0..len {
                    v.push(self.i32()?);
                }
                Tag::IntArray(v)
            }
            TAG_LONG_ARRAY => {
                let len = self.i32()?;
                if len < 0 {
                    return err("negative array length");
                }
                let mut v = Vec::with_capacity((len as usize).min(65536));
                for _ in 0..len {
                    v.push(self.i64()?);
                }
                Tag::LongArray(v)
            }
            other => return err(format!("unknown tag type {other}")),
        })
    }
}

/// Decode an unnamed root compound (the format used on the network).
pub fn decode_unnamed(buf: &[u8]) -> Result<(Tag, usize)> {
    let mut r = Reader { buf, pos: 0 };
    let t = r.u8()?;
    if t != TAG_COMPOUND {
        return err(format!("expected compound root, got tag {t}"));
    }
    let value = r.payload(t, 0)?;
    Ok((value, r.pos))
}

/// Decode a named root tag (the format used in files and in a few packets).
pub fn decode_named(buf: &[u8]) -> Result<(String, Tag, usize)> {
    let mut r = Reader { buf, pos: 0 };
    let t = r.u8()?;
    if t == TAG_END {
        return err("empty nbt");
    }
    let name = r.string()?;
    let value = r.payload(t, 0)?;
    Ok((name, value, r.pos))
}

// ---------------------------------------------------------------------------
// encoding
// ---------------------------------------------------------------------------

pub fn encode_unnamed(root: &Tag) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(TAG_COMPOUND);
    write_payload(&mut out, root);
    out
}

pub fn encode_named(name: &str, root: &Tag) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(type_id(root));
    write_string(&mut out, name);
    write_payload(&mut out, root);
    out
}

pub fn type_id(tag: &Tag) -> u8 {
    match tag {
        Tag::Byte(_) => TAG_BYTE,
        Tag::Short(_) => TAG_SHORT,
        Tag::Int(_) => TAG_INT,
        Tag::Long(_) => TAG_LONG,
        Tag::Float(_) => TAG_FLOAT,
        Tag::Double(_) => TAG_DOUBLE,
        Tag::ByteArray(_) => TAG_BYTE_ARRAY,
        Tag::String(_) => TAG_STRING,
        Tag::List(_) => TAG_LIST,
        Tag::Compound(_) => TAG_COMPOUND,
        Tag::IntArray(_) => TAG_INT_ARRAY,
        Tag::LongArray(_) => TAG_LONG_ARRAY,
    }
}

fn write_string(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    out.extend_from_slice(&(b.len() as u16).to_be_bytes());
    out.extend_from_slice(b);
}

fn write_payload(out: &mut Vec<u8>, tag: &Tag) {
    match tag {
        Tag::Byte(v) => out.push(*v as u8),
        Tag::Short(v) => out.extend_from_slice(&v.to_be_bytes()),
        Tag::Int(v) => out.extend_from_slice(&v.to_be_bytes()),
        Tag::Long(v) => out.extend_from_slice(&v.to_be_bytes()),
        Tag::Float(v) => out.extend_from_slice(&v.to_bits().to_be_bytes()),
        Tag::Double(v) => out.extend_from_slice(&v.to_bits().to_be_bytes()),
        Tag::ByteArray(v) => {
            out.extend_from_slice(&(v.len() as i32).to_be_bytes());
            out.extend_from_slice(v);
        }
        Tag::String(s) => write_string(out, s),
        Tag::List(items) => {
            let elem = items.first().map(type_id).unwrap_or(TAG_END);
            out.push(elem);
            out.extend_from_slice(&(items.len() as i32).to_be_bytes());
            for i in items {
                write_payload(out, i);
            }
        }
        Tag::Compound(map) => {
            for (k, v) in map {
                out.push(type_id(v));
                write_string(out, k);
                write_payload(out, v);
            }
            out.push(TAG_END);
        }
        Tag::IntArray(v) => {
            out.extend_from_slice(&(v.len() as i32).to_be_bytes());
            for i in v {
                out.extend_from_slice(&i.to_be_bytes());
            }
        }
        Tag::LongArray(v) => {
            out.extend_from_slice(&(v.len() as i32).to_be_bytes());
            for i in v {
                out.extend_from_slice(&i.to_be_bytes());
            }
        }
    }
}

impl fmt::Display for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A compact, JSON-ish rendering, handy for debugging packet dumps.
        match self {
            Tag::Byte(v) => write!(f, "{v}b"),
            Tag::Short(v) => write!(f, "{v}s"),
            Tag::Int(v) => write!(f, "{v}"),
            Tag::Long(v) => write!(f, "{v}L"),
            Tag::Float(v) => write!(f, "{v}f"),
            Tag::Double(v) => write!(f, "{v}d"),
            Tag::ByteArray(v) => write!(f, "[B;{}]", v.len()),
            Tag::String(s) => write!(f, "\"{s}\""),
            Tag::List(items) => {
                write!(f, "[")?;
                for (i, t) in items.iter().enumerate() {
                    if i > 0 {
                        write!(f, ",")?;
                    }
                    write!(f, "{t}")?;
                }
                write!(f, "]")
            }
            Tag::Compound(map) => {
                write!(f, "{{")?;
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        write!(f, ",")?;
                    }
                    write!(f, "{k}:{v}")?;
                }
                write!(f, "}}")
            }
            Tag::IntArray(v) => write!(f, "[I;{}]", v.len()),
            Tag::LongArray(v) => write!(f, "[L;{}]", v.len()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut inner = BTreeMap::new();
        inner.insert("min_y".to_string(), Tag::Int(-64));
        inner.insert("height".to_string(), Tag::Int(384));
        inner.insert("name".to_string(), Tag::String("minecraft:overworld".into()));
        inner.insert(
            "list".to_string(),
            Tag::List(vec![Tag::Int(1), Tag::Int(2), Tag::Int(3)]),
        );
        let root = Tag::Compound(inner);
        let bytes = encode_unnamed(&root);
        let (decoded, used) = decode_unnamed(&bytes).unwrap();
        assert_eq!(used, bytes.len());
        assert_eq!(decoded.path("height").unwrap().as_i64(), Some(384));
        assert_eq!(
            decoded.path("name").unwrap().as_str(),
            Some("minecraft:overworld")
        );
        assert_eq!(decoded.path("list/2").unwrap().as_i64(), Some(3));
    }

    #[test]
    fn rejects_truncated_input() {
        let root = Tag::Compound(BTreeMap::from([("a".into(), Tag::Long(7))]));
        let mut bytes = encode_unnamed(&root);
        bytes.truncate(bytes.len() - 3);
        assert!(decode_unnamed(&bytes).is_err());
    }
}
