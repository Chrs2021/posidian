//! Android's Parcel format, written as AIDL's generated code writes it (for the radio HAL's
//! responses and indications, ril.rs; libgbinder sends the bytes, after the interface's header):
//! little-endian 32-bit words; a String as UTF-16 with its length in units, a NUL and padding to
//! 4 bytes (null: length -1); byte[] as its length and the bytes, padded; a structured parcelable
//! as its size in bytes (that word included) and its fields, preceded by 1 (0: null) where it is
//! an argument, an array element or a field of another; a union as its tag and that member (no
//! size word).

pub const INT_MAX: i32 = i32::MAX;

#[derive(Default)]
pub struct P(pub Vec<u8>);

impl P {
    pub fn new() -> P {
        P(Vec::new())
    }

    pub fn i32(&mut self, v: i32) -> &mut P {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn i64(&mut self, v: i64) -> &mut P {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn bool(&mut self, v: bool) -> &mut P {
        self.i32(v as i32)
    }

    /// a byte field or argument: a whole word, as Java's Parcel.writeByte
    pub fn byte(&mut self, v: u8) -> &mut P {
        self.i32(v as i8 as i32)
    }

    fn pad(&mut self) {
        while self.0.len() % 4 != 0 {
            self.0.push(0);
        }
    }

    pub fn str(&mut self, s: Option<&str>) -> &mut P {
        match s {
            None => self.i32(-1),
            Some(s) => {
                let u: Vec<u16> = s.encode_utf16().collect();
                self.i32(u.len() as i32);
                for c in u.iter().chain(std::iter::once(&0)) {
                    self.0.extend_from_slice(&c.to_le_bytes());
                }
                self.pad();
                self
            }
        }
    }

    /// a non-null String
    pub fn s(&mut self, s: &str) -> &mut P {
        self.str(Some(s))
    }

    pub fn bytes(&mut self, b: &[u8]) -> &mut P {
        self.i32(b.len() as i32);
        self.0.extend_from_slice(b);
        self.pad();
        self
    }

    pub fn strs(&mut self, v: &[&str]) -> &mut P {
        self.i32(v.len() as i32);
        for s in v {
            self.s(s);
        }
        self
    }

    /// a structured parcelable's body: its size, then what `f` writes
    pub fn body(&mut self, f: impl FnOnce(&mut P)) -> &mut P {
        let start = self.0.len();
        self.i32(0);
        f(self);
        let size = (self.0.len() - start) as i32;
        self.0[start..start + 4].copy_from_slice(&size.to_le_bytes());
        self
    }

    /// a non-null parcelable as an argument, field or array element: 1, then its body
    pub fn obj(&mut self, f: impl FnOnce(&mut P)) -> &mut P {
        self.i32(1);
        self.body(f)
    }

    pub fn null(&mut self) -> &mut P {
        self.i32(0)
    }

    /// an array of parcelables
    pub fn objs<T>(&mut self, v: &[T], mut f: impl FnMut(&mut P, &T)) -> &mut P {
        self.i32(v.len() as i32);
        for x in v {
            self.obj(|p| f(p, x));
        }
        self
    }

    /// a union field holding its first member, `boolean noinit` (all the radio's unions start
    /// with it): 1 (non-null), the tag 0, false. A union has no size word, only its tag
    pub fn noinit(&mut self) -> &mut P {
        self.i32(1).i32(0).bool(false)
    }
}

/// what a request's parcel holds, read in order (gbinder::Reader in the service; a byte slice
/// in the tests)
pub trait Read {
    fn i32(&mut self) -> Option<i32>;
    #[allow(dead_code)] // the service reads strings through gbinder::Reader's own
    fn string16(&mut self) -> Option<String>;
    /// a parcelable argument: false when null; its size is read and skipped over by the caller
    fn parcelable(&mut self) -> bool {
        self.i32().unwrap_or(0) != 0 && self.i32().is_some()
    }
}

impl Read for crate::gbinder::Reader {
    fn i32(&mut self) -> Option<i32> {
        crate::gbinder::Reader::i32(self)
    }
    fn string16(&mut self) -> Option<String> {
        crate::gbinder::Reader::string16(self)
    }
}

/// a parcel in memory, for the tests
#[cfg(test)]
pub struct Bytes<'a>(pub &'a [u8], pub usize);

#[cfg(test)]
impl Read for Bytes<'_> {
    fn i32(&mut self) -> Option<i32> {
        let b = self.0.get(self.1..self.1 + 4)?;
        self.1 += 4;
        Some(i32::from_le_bytes(b.try_into().ok()?))
    }
    fn string16(&mut self) -> Option<String> {
        let n = self.i32()?;
        if n < 0 {
            return None;
        }
        let n = n as usize;
        let b = self.0.get(self.1..self.1 + n * 2)?;
        let u: Vec<u16> = b.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        self.1 += (n + 1) * 2;
        self.1 = (self.1 + 3) & !3;
        Some(String::from_utf16_lossy(&u))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_and_padding() {
        let mut p = P::new();
        p.s("ab");
        // length 2, 'a' 'b' NUL as UTF-16 (6 bytes), padded to 8
        assert_eq!(p.0, vec![2, 0, 0, 0, b'a', 0, b'b', 0, 0, 0, 0, 0]);
        let mut p = P::new();
        p.str(None).bytes(&[1, 2, 3]);
        assert_eq!(p.0, vec![0xff, 0xff, 0xff, 0xff, 3, 0, 0, 0, 1, 2, 3, 0]);
        let mut r = Bytes(&P::new().s("héllo").i32(7).0.clone(), 0);
        assert_eq!(r.string16().as_deref(), Some("héllo"));
        assert_eq!(r.i32(), Some(7));
    }

    #[test]
    fn parcelable_size() {
        let mut p = P::new();
        p.obj(|p| {
            p.i32(5).s("x");
        });
        // 1 (non-null), size 16 (size word + int + "x" as 8 bytes), 5, "x"
        assert_eq!(&p.0[..8], &[1, 0, 0, 0, 16, 0, 0, 0]);
        assert_eq!(p.0.len(), 4 + 16);
    }
}
