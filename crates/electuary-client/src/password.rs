//! Encrypting secrets with a password, for apps with no keystore to hold a key: the command-line
//! wallet's file, and recovery phrases in browsers. Argon2id stretches the password, and
//! XChaCha20-Poly1305 encrypts.
//!
//! [`Sealed`] says how much Argon2 work it was made with, so the cost can rise later without
//! breaking what was stored before. Opening refuses absurd costs, so a tampered copy can't make
//! the app use all its memory.

use std::fmt;

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use electuary_xsl::vault::{base64url_decode, base64url_encode};
use rand_core::{CryptoRng, RngCore};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

/// Argon2 memory, in KiB, for anything sealed now. Each [`open`] needs this much memory.
pub const M_KIB: u32 = 64 * 1024;
/// Argon2 passes for anything sealed now.
pub const T_COST: u32 = 3;
/// The most Argon2 work [`open`] accepts.
const MAX_M_KIB: u32 = 1024 * 1024;
const MAX_T_COST: u32 = 64;

/// Something encrypted with a password, with what it takes to open it. As JSON, its byte fields
/// are base64url.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    /// Argon2 memory, in KiB.
    pub m_kib: u32,
    /// Argon2 passes.
    pub t_cost: u32,
    #[serde(with = "b64")]
    pub salt: Vec<u8>,
    #[serde(with = "b64")]
    pub nonce: Vec<u8>,
    #[serde(with = "b64")]
    pub ciphertext: Vec<u8>,
}

/// Why [`open`] failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    /// The password is wrong, or what was stored has been changed.
    WrongPassword,
    /// It asks for far more Argon2 work than anything this library makes.
    TooMuchWork,
    /// It isn't something [`seal`] made.
    Damaged,
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WrongPassword => "wrong password, or it has been changed",
            Self::TooMuchWork => {
                "asks for far more password-hashing work than usual, so it may have been tampered with"
            }
            Self::Damaged => "it's damaged",
        })
    }
}

impl std::error::Error for OpenError {}

fn key(
    password: &str,
    salt: &[u8],
    m_kib: u32,
    t_cost: u32,
) -> Result<Zeroizing<[u8; 32]>, OpenError> {
    let params = Params::new(m_kib, t_cost, 1, Some(32)).map_err(|_| OpenError::Damaged)?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, &mut *key)
        .map_err(|_| OpenError::Damaged)?;
    Ok(key)
}

/// Encrypt `plain` with `password`. Apps pass [`M_KIB`] and [`T_COST`], or a small cost in tests.
///
/// # Panics
/// If the cost is outside what Argon2 allows (`m_kib` under 8, or `t_cost` of 0).
pub fn seal(
    plain: &[u8],
    password: &str,
    m_kib: u32,
    t_cost: u32,
    rng: &mut (impl RngCore + CryptoRng),
) -> Sealed {
    let mut salt = vec![0u8; 16];
    let mut nonce = vec![0u8; 24];
    rng.fill_bytes(&mut salt);
    rng.fill_bytes(&mut nonce);
    let key = key(password, &salt, m_kib, t_cost).expect("a cost Argon2 allows");
    let ciphertext = XChaCha20Poly1305::new((&*key).into())
        .encrypt(XNonce::from_slice(&nonce), plain)
        .expect("XChaCha20-Poly1305 encrypts any length an app has");
    Sealed {
        m_kib,
        t_cost,
        salt,
        nonce,
        ciphertext,
    }
}

/// Decrypt what [`seal`] made.
pub fn open(sealed: &Sealed, password: &str) -> Result<Zeroizing<Vec<u8>>, OpenError> {
    if sealed.nonce.len() != 24 || sealed.salt.len() < 16 {
        return Err(OpenError::Damaged);
    }
    if sealed.m_kib > MAX_M_KIB || sealed.t_cost > MAX_T_COST {
        return Err(OpenError::TooMuchWork);
    }
    let key = key(password, &sealed.salt, sealed.m_kib, sealed.t_cost)?;
    XChaCha20Poly1305::new((&*key).into())
        .decrypt(
            XNonce::from_slice(&sealed.nonce),
            sealed.ciphertext.as_slice(),
        )
        .map(Zeroizing::new)
        .map_err(|_| OpenError::WrongPassword)
}

mod b64 {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64url_encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        base64url_decode(&text).map_err(|_| serde::de::Error::custom("not base64url"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand_chacha::rand_core::SeedableRng;
    use rand_chacha::ChaCha20Rng;

    fn sealed() -> Sealed {
        let mut rng = ChaCha20Rng::seed_from_u64(7);
        seal(b"abandon ability", "hunter2", 1024, 1, &mut rng)
    }

    #[test]
    fn opens_only_with_its_password() {
        let s = sealed();
        assert!(!serde_json::to_string(&s).unwrap().contains("abandon"));
        assert_eq!(&**open(&s, "hunter2").unwrap(), b"abandon ability");
        assert_eq!(open(&s, "hunter3"), Err(OpenError::WrongPassword));
        let back: Sealed = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn tampering_is_caught() {
        let mut s = sealed();
        s.ciphertext[0] ^= 1;
        assert_eq!(open(&s, "hunter2"), Err(OpenError::WrongPassword));
        let mut s = sealed();
        s.m_kib = MAX_M_KIB + 1;
        assert_eq!(open(&s, "hunter2"), Err(OpenError::TooMuchWork));
        let mut s = sealed();
        s.nonce.pop();
        assert_eq!(open(&s, "hunter2"), Err(OpenError::Damaged));
        let mut s = sealed();
        s.m_kib = 1;
        assert_eq!(open(&s, "hunter2"), Err(OpenError::Damaged));
    }
}
