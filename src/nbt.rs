//! Minimal, allocation-friendly NBT reader (big-endian Java edition format).
//!
//! Strings are Java "modified UTF-8"; we decode them as UTF-8 lossily, which only
//! differs for embedded NUL and supplementary characters (irrelevant for block names).

use anyhow::{bail, Result};

#[derive(Debug, Clone, PartialEq)]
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
    Compound(Vec<(String, Tag)>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}

impl Tag {
    pub fn get(&self, key: &str) -> Option<&Tag> {
        match self {
            Tag::Compound(v) => v.iter().find(|(k, _)| k == key).map(|(_, t)| t),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Tag::Byte(v) => Some(v as i64),
            Tag::Short(v) => Some(v as i64),
            Tag::Int(v) => Some(v as i64),
            Tag::Long(v) => Some(v),
            _ => None,
        }
    }
    pub fn as_i32(&self) -> Option<i32> {
        self.as_i64().map(|v| v as i32)
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Tag::String(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_list(&self) -> Option<&[Tag]> {
        match self {
            Tag::List(v) => Some(v),
            _ => None,
        }
    }
    pub fn as_compound(&self) -> Option<&[(String, Tag)]> {
        match self {
            Tag::Compound(v) => Some(v),
            _ => None,
        }
    }
    pub fn as_long_array(&self) -> Option<&[i64]> {
        match self {
            Tag::LongArray(v) => Some(v),
            _ => None,
        }
    }
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    #[inline]
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.p + n > self.b.len() {
            bail!("NBT: unexpected end of data at {} (+{})", self.p, n);
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn len(&mut self) -> Result<usize> {
        let n = self.i32()?;
        if n < 0 {
            bail!("NBT: negative length {n}");
        }
        Ok(n as usize)
    }
    fn string(&mut self) -> Result<String> {
        let n = self.u16()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }

    fn payload(&mut self, ty: u8, depth: u32) -> Result<Tag> {
        if depth > 512 {
            bail!("NBT: nesting too deep");
        }
        Ok(match ty {
            1 => Tag::Byte(self.u8()? as i8),
            2 => Tag::Short(self.i16()?),
            3 => Tag::Int(self.i32()?),
            4 => Tag::Long(self.i64()?),
            5 => Tag::Float(f32::from_bits(self.i32()? as u32)),
            6 => Tag::Double(f64::from_bits(self.i64()? as u64)),
            7 => {
                let n = self.len()?;
                Tag::ByteArray(self.take(n)?.to_vec())
            }
            8 => Tag::String(self.string()?),
            9 => {
                let et = self.u8()?;
                let n = self.len()?;
                if et == 0 && n > 0 {
                    bail!("NBT: list of End with length {n}");
                }
                let mut v = Vec::with_capacity(n.min(1 << 16));
                for _ in 0..n {
                    v.push(self.payload(et, depth + 1)?);
                }
                Tag::List(v)
            }
            10 => {
                let mut v = Vec::new();
                loop {
                    let t = self.u8()?;
                    if t == 0 {
                        break;
                    }
                    let k = self.string()?;
                    v.push((k, self.payload(t, depth + 1)?));
                }
                Tag::Compound(v)
            }
            11 => {
                let n = self.len()?;
                let raw = self.take(n.checked_mul(4).ok_or_else(|| anyhow::anyhow!("len"))?)?;
                Tag::IntArray(raw.chunks_exact(4).map(|c| i32::from_be_bytes(c.try_into().unwrap())).collect())
            }
            12 => {
                let n = self.len()?;
                let raw = self.take(n.checked_mul(8).ok_or_else(|| anyhow::anyhow!("len"))?)?;
                Tag::LongArray(raw.chunks_exact(8).map(|c| i64::from_be_bytes(c.try_into().unwrap())).collect())
            }
            t => bail!("NBT: unknown tag type {t}"),
        })
    }
}

/// Parse an uncompressed NBT blob with a named root tag. Returns the root payload.
pub fn parse(bytes: &[u8]) -> Result<Tag> {
    let mut r = Reader { b: bytes, p: 0 };
    let ty = r.u8()?;
    if ty == 0 {
        bail!("NBT: root is End tag");
    }
    let _name = r.string()?;
    r.payload(ty, 0)
}

/// Parse a gzip-compressed NBT file such as level.dat.
pub fn parse_gzip_file(path: &std::path::Path) -> Result<Tag> {
    use std::io::Read;
    let f = std::fs::File::open(path)?;
    let mut d = flate2::read::GzDecoder::new(f);
    let mut buf = Vec::new();
    d.read_to_end(&mut buf)?;
    parse(&buf)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Tiny NBT writer used only to build test fixtures.
    pub fn write_named(out: &mut Vec<u8>, name: &str, t: &Tag) {
        out.push(type_id(t));
        write_str(out, name);
        write_payload(out, t);
    }
    fn type_id(t: &Tag) -> u8 {
        match t {
            Tag::Byte(_) => 1,
            Tag::Short(_) => 2,
            Tag::Int(_) => 3,
            Tag::Long(_) => 4,
            Tag::Float(_) => 5,
            Tag::Double(_) => 6,
            Tag::ByteArray(_) => 7,
            Tag::String(_) => 8,
            Tag::List(_) => 9,
            Tag::Compound(_) => 10,
            Tag::IntArray(_) => 11,
            Tag::LongArray(_) => 12,
        }
    }
    fn write_str(out: &mut Vec<u8>, s: &str) {
        out.extend_from_slice(&(s.len() as u16).to_be_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    fn write_payload(out: &mut Vec<u8>, t: &Tag) {
        match t {
            Tag::Byte(v) => out.push(*v as u8),
            Tag::Short(v) => out.extend_from_slice(&v.to_be_bytes()),
            Tag::Int(v) => out.extend_from_slice(&v.to_be_bytes()),
            Tag::Long(v) => out.extend_from_slice(&v.to_be_bytes()),
            Tag::Float(v) => out.extend_from_slice(&v.to_be_bytes()),
            Tag::Double(v) => out.extend_from_slice(&v.to_be_bytes()),
            Tag::ByteArray(v) => {
                out.extend_from_slice(&(v.len() as i32).to_be_bytes());
                out.extend_from_slice(v);
            }
            Tag::String(s) => write_str(out, s),
            Tag::List(v) => {
                out.push(v.first().map(type_id).unwrap_or(0));
                out.extend_from_slice(&(v.len() as i32).to_be_bytes());
                for e in v {
                    write_payload(out, e);
                }
            }
            Tag::Compound(v) => {
                for (k, e) in v {
                    write_named(out, k, e);
                }
                out.push(0);
            }
            Tag::IntArray(v) => {
                out.extend_from_slice(&(v.len() as i32).to_be_bytes());
                for e in v {
                    out.extend_from_slice(&e.to_be_bytes());
                }
            }
            Tag::LongArray(v) => {
                out.extend_from_slice(&(v.len() as i32).to_be_bytes());
                for e in v {
                    out.extend_from_slice(&e.to_be_bytes());
                }
            }
        }
    }

    #[test]
    fn roundtrip_all_types() {
        let t = Tag::Compound(vec![
            ("b".into(), Tag::Byte(-3)),
            ("s".into(), Tag::Short(-300)),
            ("i".into(), Tag::Int(123456)),
            ("l".into(), Tag::Long(-1)),
            ("f".into(), Tag::Float(1.5)),
            ("d".into(), Tag::Double(-2.25)),
            ("ba".into(), Tag::ByteArray(vec![1, 2, 255])),
            ("str".into(), Tag::String("minecraft:stone".into())),
            ("list".into(), Tag::List(vec![Tag::Int(1), Tag::Int(2)])),
            ("empty".into(), Tag::List(vec![])),
            ("ia".into(), Tag::IntArray(vec![-1, 7])),
            ("la".into(), Tag::LongArray(vec![i64::MIN, i64::MAX])),
            ("c".into(), Tag::Compound(vec![("x".into(), Tag::Byte(1))])),
        ]);
        let mut buf = Vec::new();
        write_named(&mut buf, "", &t);
        let back = parse(&buf).unwrap();
        assert_eq!(back, t);
        assert_eq!(back.get("i").unwrap().as_i32(), Some(123456));
        assert_eq!(back.get("str").unwrap().as_str(), Some("minecraft:stone"));
    }

    #[test]
    fn truncated_input_is_an_error() {
        let t = Tag::Compound(vec![("la".into(), Tag::LongArray(vec![1, 2, 3]))]);
        let mut buf = Vec::new();
        write_named(&mut buf, "", &t);
        for cut in 0..buf.len() {
            assert!(parse(&buf[..cut]).is_err(), "cut at {cut} should fail");
        }
    }

    #[test]
    fn negative_length_rejected() {
        let mut buf = vec![12u8, 0, 0];
        buf.extend_from_slice(&(-5i32).to_be_bytes());
        assert!(parse(&buf).is_err());
    }
}
