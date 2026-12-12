//! The encrypted wallet file: Argon2id stretches the password, XChaCha20-Poly1305 encrypts the
//! recovery phrase, server list and wallet state together.

use std::io::Write;
use std::path::Path;

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use electuary_client::WalletState;
use electuary_xsl::vault::{base64url_decode, base64url_encode};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zeroize::Zeroizing;

/// The current file format: its binary fields are base64url.
const FORMAT: &str = "electuary-wallet-v2";
/// The first format, with hex fields. It still opens, and is rewritten as v2 on the next save.
const FORMAT_V1: &str = "electuary-wallet-v1";
// Tests use a small cost so they run quickly in debug builds.
const M_KIB: u32 = if cfg!(test) { 1024 } else { 64 * 1024 };
const T_COST: u32 = 3;
/// The most Argon2 work a wallet file may ask for. The file says what it was made with, so
/// without a cap a tampered file could make opening it take all the machine's memory.
const MAX_M_KIB: u32 = 4 * 1024 * 1024;
const MAX_T_COST: u32 = 64;

/// What the file protects.
#[derive(Serialize, Deserialize)]
pub struct Contents {
    pub phrase: Zeroizing<String>,
    pub servers: Vec<String>,
    pub state: WalletState,
}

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

pub fn save(path: &Path, password: &str, contents: &Contents) -> Result<(), String> {
    let plain = Zeroizing::new(serde_json::to_vec(contents).map_err(|e| e.to_string())?);
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut nonce);
    let key = key(password, &salt, M_KIB, T_COST)?;
    let cipher = XChaCha20Poly1305::new((&*key).into());
    let ciphertext = cipher
        .encrypt(XNonce::from_slice(&nonce), plain.as_slice())
        .map_err(|_| "encryption failed".to_string())?;
    let envelope = json!({
        "format": FORMAT,
        "m_kib": M_KIB,
        "t_cost": T_COST,
        "salt": base64url_encode(&salt),
        "nonce": base64url_encode(&nonce),
        "ciphertext": base64url_encode(&ciphertext),
    });
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // Write beside the target, readable only by its owner from the start, flush it to disk and
    // rename, so a crash never leaves a half-written wallet.
    let tmp = path.with_extension("tmp");
    let io = |e: std::io::Error| format!("{}: {e}", tmp.display());
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp).map_err(io)?;
    file.write_all(&serde_json::to_vec_pretty(&envelope).expect("JSON"))
        .map_err(io)?;
    file.sync_all().map_err(io)?;
    drop(file);
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
    // Make the rename itself durable.
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

pub fn load(path: &Path, password: &str) -> Result<Contents, String> {
    let raw = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let env: Envelope = serde_json::from_slice(&raw)
        .map_err(|e| format!("{} isn't a wallet file: {e}", path.display()))?;
    let decode = |s: &str| {
        match env.format.as_str() {
            FORMAT => base64url_decode(s).ok(),
            FORMAT_V1 => hex::decode(s).ok(),
            _ => None,
        }
        .ok_or_else(|| {
            if [FORMAT, FORMAT_V1].contains(&env.format.as_str()) {
                "corrupt wallet file".to_string()
            } else {
                format!(
                    "unsupported wallet format {:?}; a newer version of this wallet may read it",
                    env.format
                )
            }
        })
    };
    let (salt, nonce, ciphertext) = (
        decode(&env.salt)?,
        decode(&env.nonce)?,
        decode(&env.ciphertext)?,
    );
    if nonce.len() != 24 || salt.len() < 16 {
        return Err("corrupt wallet file".into());
    }
    if env.m_kib > MAX_M_KIB || env.t_cost > MAX_T_COST {
        return Err("the wallet file asks for more password-hashing work than this wallet allows; it may have been tampered with".into());
    }
    let key = key(password, &salt, env.m_kib, env.t_cost)?;
    let cipher = XChaCha20Poly1305::new((&*key).into());
    let plain = Zeroizing::new(
        cipher
            .decrypt(XNonce::from_slice(&nonce), ciphertext.as_slice())
            .map_err(|_| "wrong password, or the wallet file is damaged".to_string())?,
    );
    serde_json::from_slice(&plain).map_err(|e| format!("corrupt wallet contents: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use electuary_xsl::params::Network;

    fn contents() -> Contents {
        Contents {
            phrase: Zeroizing::new("words".into()),
            servers: vec!["https://example.org".into()],
            state: WalletState::new(Network::Devnet),
        }
    }

    #[test]
    fn wallets_save_and_open_and_v1_files_still_open() {
        let dir = std::env::temp_dir().join(format!("electuary-store-{}", std::process::id()));
        let path = dir.join("w.wallet");
        save(&path, "password", &contents()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let opened = load(&path, "password").unwrap();
        assert_eq!(opened.servers, contents().servers);
        assert!(load(&path, "wrong").is_err());

        // Rewrite the file as v1 would have written it.
        let mut env: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for field in ["salt", "nonce", "ciphertext"] {
            let bytes = base64url_decode(env[field].as_str().unwrap()).unwrap();
            env[field] = hex::encode(bytes).into();
        }
        env["format"] = FORMAT_V1.into();
        std::fs::write(&path, env.to_string()).unwrap();
        assert_eq!(load(&path, "password").unwrap().servers, contents().servers);

        // A file asking for absurd password-hashing work is refused before any is done.
        env["m_kib"] = (MAX_M_KIB + 1).into();
        std::fs::write(&path, env.to_string()).unwrap();
        assert!(load(&path, "password").err().unwrap().contains("tampered"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
