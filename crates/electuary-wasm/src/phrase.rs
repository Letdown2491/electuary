//! Encrypting a recovery phrase with a password, since browsers have nothing like the Android
//! Keystore. Argon2id stretches the password and XChaCha20-Poly1305 encrypts, as the command-line
//! wallet does with its file.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use electuary_xsl::vault::{base64url_decode, base64url_encode};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const FORMAT: &str = "electuary-phrase-v1";
// Tests use a small cost so they run quickly.
const M_KIB: u32 = if cfg!(test) { 1024 } else { 64 * 1024 };
const T_COST: u32 = 3;
/// The most Argon2 work an envelope may ask for. It says what it was made with, so without a cap
/// a tampered one could make opening it take all the browser's memory.
const MAX_M_KIB: u32 = 1024 * 1024;
const MAX_T_COST: u32 = 64;

#[derive(Serialize, Deserialize)]
struct Envelope {
    format: String,
    m_kib: u32,
    t_cost: u32,
    salt: String,
    nonce: String,
    ciphertext: String,
}

fn key(
    password: &str,
    salt: &[u8],
    m_kib: u32,
    t_cost: u32,
) -> Result<Zeroizing<[u8; 32]>, String> {
    let params = Params::new(m_kib, t_cost, 1, Some(32)).map_err(|e| e.to_string())?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, &mut *key)
        .map_err(|e| e.to_string())?;
    Ok(key)
}

pub(crate) fn encrypt(phrase: &[u8], password: &str) -> Result<String, String> {
    if password.is_empty() {
        return Err("the password is empty".into());
    }
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut nonce);
    let key = key(password, &salt, M_KIB, T_COST)?;
    let ciphertext = XChaCha20Poly1305::new((&*key).into())
        .encrypt(XNonce::from_slice(&nonce), phrase)
        .map_err(|_| "encryption failed".to_string())?;
    let envelope = Envelope {
        format: FORMAT.into(),
        m_kib: M_KIB,
        t_cost: T_COST,
        salt: base64url_encode(&salt),
        nonce: base64url_encode(&nonce),
        ciphertext: base64url_encode(&ciphertext),
    };
    Ok(serde_json::to_string(&envelope).expect("plain data"))
}

pub(crate) fn decrypt(envelope: &str, password: &str) -> Result<Zeroizing<Vec<u8>>, String> {
    let corrupt = || "that isn't an encrypted recovery phrase, or it's damaged".to_string();
    let env: Envelope = serde_json::from_str(envelope).map_err(|_| corrupt())?;
    if env.format != FORMAT {
        return Err(format!(
            "unsupported format {:?}; a newer version may read it",
            env.format
        ));
    }
    let decode = |s: &str| base64url_decode(s).map_err(|_| corrupt());
    let (salt, nonce, ciphertext) = (
        decode(&env.salt)?,
        decode(&env.nonce)?,
        decode(&env.ciphertext)?,
    );
    if nonce.len() != 24 || salt.len() < 16 {
        return Err(corrupt());
    }
    if env.m_kib > MAX_M_KIB || env.t_cost > MAX_T_COST {
        return Err("it asks for more password-hashing work than this library allows; it may have been tampered with".into());
    }
    let key = key(password, &salt, env.m_kib, env.t_cost)?;
    XChaCha20Poly1305::new((&*key).into())
        .decrypt(XNonce::from_slice(&nonce), ciphertext.as_slice())
        .map(Zeroizing::new)
        .map_err(|_| "wrong password, or it's damaged".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_wrong_password() {
        let sealed = encrypt(b"abandon ability", "hunter2").unwrap();
        assert!(!sealed.contains("abandon"));
        assert_eq!(&**decrypt(&sealed, "hunter2").unwrap(), b"abandon ability");
        assert!(decrypt(&sealed, "hunter3")
            .unwrap_err()
            .contains("wrong password"));
        assert!(encrypt(b"x", "").is_err());
    }

    #[test]
    fn tampering_is_caught() {
        let sealed = encrypt(b"abandon ability", "pw").unwrap();
        let mut env: Envelope = serde_json::from_str(&sealed).unwrap();
        env.m_kib = MAX_M_KIB + 1;
        let greedy = serde_json::to_string(&env).unwrap();
        assert!(decrypt(&greedy, "pw").unwrap_err().contains("tampered"));
        env.m_kib = M_KIB;
        env.format = "electuary-phrase-v9".into();
        let newer = serde_json::to_string(&env).unwrap();
        assert!(decrypt(&newer, "pw").unwrap_err().contains("unsupported"));
        assert!(decrypt("{}", "pw").is_err());
        assert!(decrypt("not json", "pw").is_err());
    }
}
