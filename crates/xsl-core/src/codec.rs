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
