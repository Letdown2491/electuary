//! Scruple's canonical varint: unsigned LEB128 with no redundant trailing zero groups.

/// Errors from reading canonical varints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarintError {
    /// The input ended in the middle of a varint.
    UnexpectedEof,
    /// The varint has a redundant final zero group, so another encoding is shorter.
    NonCanonical,
    /// The value does not fit in a `u64`.
    Overflow,
}

impl core::fmt::Display for VarintError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::UnexpectedEof => "unexpected end of input in varint",
            Self::NonCanonical => "non-canonical varint encoding",
            Self::Overflow => "varint overflows u64",
        })
    }
}

impl std::error::Error for VarintError {}

/// Append `v` to `out` as a canonical varint.
pub fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

/// Read a canonical varint from the start of `input`, returning the value and the bytes used.
pub fn read_varint(input: &[u8]) -> Result<(u64, usize), VarintError> {
    let mut value: u64 = 0;
    for (i, &byte) in input.iter().enumerate() {
        let group = u64::from(byte & 0x7f);
        let shift = 7 * i as u32;
        if shift >= 64 || (shift == 63 && group > 1) {
            return Err(VarintError::Overflow);
        }
        value |= group << shift;
        if byte & 0x80 == 0 {
            if i > 0 && byte == 0 {
                return Err(VarintError::NonCanonical);
            }
            return Ok((value, i + 1));
        }
    }
    Err(VarintError::UnexpectedEof)
}

/// Errors from decoding Scruple data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// The input ended early.
    UnexpectedEof,
    /// A varint was malformed.
    Varint(VarintError),
    /// Bytes were left over after the value.
    TrailingBytes(usize),
    /// A value broke a structural rule.
    Invalid(String),
}

impl core::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of input"),
            Self::Varint(e) => write!(f, "{e}"),
            Self::TrailingBytes(n) => write!(f, "{n} trailing bytes after value"),
            Self::Invalid(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for DecodeError {}

/// A cursor over bytes in Scruple's canonical encoding.
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// Start reading at the beginning of `data`.
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Bytes not yet read.
    pub fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    /// Fail unless every byte has been read.
    pub fn finish(&self) -> Result<(), DecodeError> {
        match self.remaining() {
            0 => Ok(()),
            n => Err(DecodeError::TrailingBytes(n)),
        }
    }

    /// Read `len` bytes.
    pub fn bytes(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        if self.remaining() < len {
            return Err(DecodeError::UnexpectedEof);
        }
        let out = &self.data[self.pos..self.pos + len];
        self.pos += len;
        Ok(out)
    }

    /// Read a fixed-size array.
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        Ok(self.bytes(N)?.try_into().expect("length checked"))
    }

    /// Read one byte.
    pub fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.bytes(1)?[0])
    }

    /// Read a little-endian `u32`.
    pub fn u32_le(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// Read a little-endian `u64`.
    pub fn u64_le(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    /// Read a canonical varint.
    pub fn varint(&mut self) -> Result<u64, DecodeError> {
        let (v, used) = read_varint(&self.data[self.pos..]).map_err(|e| match e {
            VarintError::UnexpectedEof => DecodeError::UnexpectedEof,
            other => DecodeError::Varint(other),
        })?;
        self.pos += used;
        Ok(v)
    }

    /// Read a canonical varint no larger than `max`.
    pub fn varint_max(&mut self, max: u64) -> Result<u64, DecodeError> {
        let v = self.varint()?;
        if v > max {
            return Err(DecodeError::Invalid(format!("value {v} exceeds {max}")));
        }
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for v in [
            0,
            1,
            127,
            128,
            300,
            16_383,
            16_384,
            u64::from(u32::MAX),
            u64::MAX,
        ] {
            let mut buf = Vec::new();
            write_varint(&mut buf, v);
            assert_eq!(read_varint(&buf), Ok((v, buf.len())));
        }
    }

    #[test]
    fn rejects_bad_encodings() {
        assert_eq!(read_varint(&[0x80, 0x00]), Err(VarintError::NonCanonical));
        assert_eq!(read_varint(&[0x80]), Err(VarintError::UnexpectedEof));
        assert_eq!(read_varint(&[]), Err(VarintError::UnexpectedEof));
        let too_long = [0xff; 10];
        assert_eq!(read_varint(&too_long), Err(VarintError::Overflow));
        let mut max = vec![0xff; 9];
        max.push(0x01);
        assert_eq!(read_varint(&max), Ok((u64::MAX, 10)));
        let mut over = vec![0xff; 9];
        over.push(0x02);
        assert_eq!(read_varint(&over), Err(VarintError::Overflow));
    }
}
