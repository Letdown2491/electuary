//! The encrypted wallet file: Argon2id stretches the password, XChaCha20-Poly1305 encrypts the
//! recovery phrase, server list and wallet state together.

use std::path::Path;

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use electuary_client::WalletState;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zeroize::Zeroizing;

const FORMAT: &str = "electuary-wallet-v1";
const M_KIB: u32 = 64 * 1024;
const T_COST: u32 = 3;

/// What the file protects.
#[derive(Serialize, Deserialize)]
pub struct Contents {
    pub phrase: String,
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
        "salt": hex::encode(salt),
        "nonce": hex::encode(nonce),
        "ciphertext": hex::encode(ciphertext),
    });
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // Write beside the target and rename, so a crash never leaves a half-written wallet.
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&envelope).expect("JSON"))
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn load(path: &Path, password: &str) -> Result<Contents, String> {
    let raw = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let env: Envelope = serde_json::from_slice(&raw)
        .map_err(|e| format!("{} isn't a wallet file: {e}", path.display()))?;
    if env.format != FORMAT {
        return Err(format!("unsupported wallet format {:?}", env.format));
    }
    let decode = |s: &str| hex::decode(s).map_err(|_| "corrupt wallet file".to_string());
    let (salt, nonce, ciphertext) = (
        decode(&env.salt)?,
        decode(&env.nonce)?,
        decode(&env.ciphertext)?,
    );
    if nonce.len() != 24 {
        return Err("corrupt wallet file".into());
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
