//! Sub-seed codes from SIP-0003, which people may know as device codes.
//!
//! A wallet's owner can give another device its own seed, made one way from the main one, so the
//! two never share a key. It travels as a code of 105 characters starting `xslsubA`. This crate
//! only reads codes. Making one needs a record of which numbers are taken, so that belongs to the
//! wallet that holds the recovery phrase.

use zeroize::Zeroizing;

use crate::keys::MasterSeed;
use crate::vault::base64url_decode;

const PREFIX: &str = "xslsubA";
const CODE_LEN: usize = 105;
/// The version, the number, the seed and a checksum.
const DECODED_LEN: usize = 1 + 4 + 64 + 4;

/// A seed made from another wallet's, and its number there.
pub struct SubSeed {
    index: u32,
    seed: MasterSeed,
}

impl SubSeed {
    /// Read a code. It must be exact: trim what was typed or pasted first.
    pub fn from_code(code: &str) -> Result<Self, String> {
        let damaged = || "that device code is mistyped or incomplete".to_string();
        let body = code.strip_prefix(PREFIX).ok_or_else(damaged)?;
        if code.len() != CODE_LEN {
            return Err(damaged());
        }
        let decoded = Zeroizing::new(base64url_decode(body).map_err(|_| damaged())?);
        if decoded.len() != DECODED_LEN {
            return Err(damaged());
        }
        let (payload, checksum) = decoded.split_at(DECODED_LEN - 4);
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"scruple-subseed-token-v1");
        hasher.update(payload);
        if hasher.finalize().as_bytes()[..4] != *checksum {
            return Err(damaged());
        }
        if payload[0] != 1 {
            return Err("that device code is from a newer version".into());
        }
        let index = u32::from_le_bytes(payload[1..5].try_into().expect("4 bytes"));
        let seed: Zeroizing<[u8; 64]> = Zeroizing::new(payload[5..].try_into().expect("64 bytes"));
        if index == 0 || *seed == [0; 64] {
            return Err("that device code isn't valid".into());
        }
        Ok(Self {
            index,
            seed: MasterSeed::from_bytes(*seed),
        })
    }

    /// Its number in the wallet that made it: 1 or more.
    pub fn index(&self) -> u32 {
        self.index
    }

    /// The seed, which works like any wallet's.
    pub fn into_seed(self) -> MasterSeed {
        self.seed
    }
}

/// Whether `text` is meant as a code, even a damaged one, rather than a recovery phrase.
pub(crate) fn looks_like_code(text: &str) -> bool {
    text.get(..6)
        .is_some_and(|start| start.eq_ignore_ascii_case("xslsub"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::tidy_typed;
    use crate::vault::base64url_encode;

    // SIP-0003's test vectors.
    const ONES_1: &str = "xslsubAAQEAAABWn92CGnkCjd5NnzggqBeK-VCu4gHnmEUoxdy41lWLnFqzkd39vEQDiKW2KiwXiFR9dQGTaC92OHe0ypmtXupYToe9lA";
    const ONES_2: &str = "xslsubAAQIAAADF_R6LnR3tNFOzh9aXx6QHNLUphCUkiGmoU0qOZR6igwEVDuf5Bgq-XQ8LJyLBJpsqGGlvi-PhBLpqaA7kvzQpDPVsOg";
    const PHRASE_1: &str = "xslsubAAQEAAADdpX_NsIenK_CIWQ_HLRGyCgtodNE-VFvfCY84YGHNXLWcRfBX9mbMQwZggJTZOcRZyI6kpfeihbg7KWuUha0QA87XVQ";
    const PHRASE: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";

    fn derive(master: &MasterSeed, index: u32) -> [u8; 64] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"scruple-subseed-v1");
        hasher.update(master.as_bytes());
        hasher.update(&index.to_le_bytes());
        let mut out = [0; 64];
        hasher.finalize_xof().fill(&mut out);
        out
    }

    fn encode(version: u8, index: u32, seed: [u8; 64]) -> String {
        let mut payload = vec![version];
        payload.extend(index.to_le_bytes());
        payload.extend(seed);
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"scruple-subseed-token-v1");
        hasher.update(&payload);
        payload.extend(&hasher.finalize().as_bytes()[..4]);
        format!("{PREFIX}{}", base64url_encode(&payload))
    }

    #[test]
    fn matches_the_sip_vectors() {
        let ones = MasterSeed::from_bytes([0x11; 64]);
        let phrase = MasterSeed::from_phrase(PHRASE).unwrap();
        for (code, master, index) in [
            (ONES_1, &ones, 1),
            (ONES_2, &ones, 2),
            (PHRASE_1, &phrase, 1),
        ] {
            let sub = SubSeed::from_code(code).unwrap();
            assert_eq!(sub.index(), index);
            let seed = sub.into_seed();
            assert_eq!(*seed.as_bytes(), derive(master, index));
            assert_eq!(encode(1, index, *seed.as_bytes()), code);
        }
        let first = SubSeed::from_code(ONES_1).unwrap().into_seed();
        assert_eq!(
            hex::encode(*first.child_seed(0)),
            "49e7a30ec8b397aec61f3fe1cab286ef4e95871d1c8edf98c5d49e0d04bbb44c"
        );
    }

    #[test]
    fn refuses_every_changed_character_and_length() {
        for i in 0..ONES_1.len() {
            for c in ['A', 'B', '_', '=', '+', ' ', 'é'] {
                let mut bad: Vec<char> = ONES_1.chars().collect();
                if bad[i] == c {
                    continue;
                }
                bad[i] = c;
                let bad: String = bad.into_iter().collect();
                assert!(SubSeed::from_code(&bad).is_err(), "{i} {c}");
            }
            assert!(SubSeed::from_code(&ONES_1[..i]).is_err(), "{i}");
        }
        for bad in [
            format!("{ONES_1}A"),
            format!("{ONES_1}="),
            format!(" {ONES_1}"),
            format!("{ONES_1}\n"),
            ONES_1.to_uppercase(),
        ] {
            assert!(SubSeed::from_code(&bad).is_err());
        }
    }

    #[test]
    fn refuses_bad_contents_with_a_good_checksum() {
        assert!(SubSeed::from_code(&encode(1, 1, [7; 64])).is_ok());
        assert!(SubSeed::from_code(&encode(1, u32::MAX, [7; 64])).is_ok());
        assert!(SubSeed::from_code(&encode(1, 0, [7; 64])).is_err());
        assert!(SubSeed::from_code(&encode(1, 1, [0; 64])).is_err());
        let newer = SubSeed::from_code(&encode(2, 1, [7; 64])).err().unwrap();
        assert!(newer.contains("newer"));
    }

    #[test]
    fn typed_text_can_be_a_phrase_or_a_code() {
        let read = |text: &str| MasterSeed::from_typed(text).map(|s| *s.as_bytes());
        let phrase = *MasterSeed::from_phrase(PHRASE).unwrap().as_bytes();
        let loose = format!("  {}\n", PHRASE.to_uppercase().replace(' ', "\n "));
        assert_eq!(read(&loose), Ok(phrase));
        assert_eq!(*tidy_typed(&loose), PHRASE);
        assert_eq!(*tidy_typed(&format!(" {PHRASE_1}\n")), PHRASE_1);
        let code = *SubSeed::from_code(PHRASE_1).unwrap().into_seed().as_bytes();
        assert_eq!(read(&format!(" {PHRASE_1}\n")), Ok(code));
        // Its case matters, and a damaged one is still called a code.
        for bad in [PHRASE_1.to_uppercase(), PHRASE_1[..50].to_string()] {
            let e = read(&bad).unwrap_err();
            assert!(e.contains("device code"), "{e}");
            assert!(!e.contains(&bad));
        }
        assert!(read("").is_err());
        assert!(read("é").is_err());
    }
}
