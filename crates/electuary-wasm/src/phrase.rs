//! Encrypting a recovery phrase with a password, since browsers have nothing like the Android
//! Keystore. The encryption is electuary-client's, which the command-line wallet
//! uses for its file.

use electuary_client::password::{self, OpenError, Sealed};
use rand_core::OsRng;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const FORMAT: &str = "electuary-phrase-v1";
// Tests use a small cost so they run quickly.
const M_KIB: u32 = if cfg!(test) { 1024 } else { password::M_KIB };

#[derive(Serialize, Deserialize)]
struct Envelope {
    format: String,
    #[serde(flatten)]
    sealed: Sealed,
}

pub(crate) fn encrypt(phrase: &[u8], password: &str) -> Result<String, String> {
    if password.is_empty() {
        return Err("the password is empty".into());
    }
    let envelope = Envelope {
        format: FORMAT.into(),
        sealed: password::seal(phrase, password, M_KIB, password::T_COST, &mut OsRng),
    };
    Ok(serde_json::to_string(&envelope).expect("plain data"))
}

pub(crate) fn decrypt(envelope: &str, password: &str) -> Result<Zeroizing<Vec<u8>>, String> {
    let corrupt = || "that isn't an encrypted recovery phrase, or it's damaged".to_string();
    // Read the format first, so a newer one is named rather than called damaged.
    let format: serde_json::Value = serde_json::from_str(envelope).map_err(|_| corrupt())?;
    match format.get("format").and_then(|f| f.as_str()) {
        Some(FORMAT) => {}
        Some(other) => {
            return Err(format!(
                "unsupported format {other:?}; a newer version may read it"
            ))
        }
        None => return Err(corrupt()),
    }
    let env: Envelope = serde_json::from_value(format).map_err(|_| corrupt())?;
    password::open(&env.sealed, password).map_err(|e| match e {
        OpenError::WrongPassword => "wrong password, or it's damaged".to_string(),
        OpenError::TooMuchWork => format!("it {e}"),
        OpenError::Damaged => corrupt(),
    })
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
        env.sealed.m_kib = u32::MAX;
        let greedy = serde_json::to_string(&env).unwrap();
        assert!(decrypt(&greedy, "pw").unwrap_err().contains("tampered"));
        env.sealed.m_kib = M_KIB;
        env.format = "electuary-phrase-v9".into();
        let newer = serde_json::to_string(&env).unwrap();
        assert!(decrypt(&newer, "pw").unwrap_err().contains("unsupported"));
        assert!(decrypt("{}", "pw").is_err());
        assert!(decrypt("not json", "pw").is_err());
    }
}
