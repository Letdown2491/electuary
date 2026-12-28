//! Multisig vaults, matching Scruple's wallet.
//!
//! A vault is M-of-N SQIsign multisig. Each cosigner derives a pool of keys from their own seed
//! (see [`crate::keys::MasterSeed::vault_key_at`]); vault address `i` commits to the threshold
//! and every cosigner's key `i`. Even indices receive and odd ones take change. A pool of one is
//! a legacy single-address vault.
//!
//! Vaults travel between wallets as `xslms1:v:` messages or `.scruple-vault.json` backups, both
//! made by Scruple's wallet. This module reads and writes the first and computes the checks the
//! second carries; the JSON itself is left to the caller.

use zeroize::Zeroizing;

use crate::params::Network;
use crate::types::{address_hash_v2, blake3_domain, MAX_MULTISIG_KEYS, PK_LEN};
use crate::Hash32;

/// Most keys in a cosigner's pool, reserve included.
pub const MAX_VAULT_POOL_SIZE: usize = 20_000;
/// Longest vault or cosigner label, in UTF-8 bytes.
pub const MAX_LABEL_BYTES: usize = 32;

const QR_TAG_DOMAIN: &[u8] = b"scruple-ms-qr-v1";
const FINGERPRINT_DOMAIN: &[u8] = b"scruple-ms-fingerprint-v1";
const BACKUP_DOMAIN: &[u8] = b"scruple-vault-backup-v1";
pub(crate) const XSLMS_VERSION: u8 = 1;
pub(crate) const XSLMS_VERSION_POOL: u8 = 2;
/// Replies whose proof also covers the joiner's device kind and name.
pub(crate) const XSLMS_VERSION_NAMED: u8 = 3;

/// What kind of device holds a cosigner's key. Shown to users; it changes nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CosignerRole {
    /// A desktop wallet.
    Desktop,
    /// A phone wallet.
    Phone,
    /// A seed kept offline on paper.
    OfflineBackup,
    /// Anything else.
    Other,
}

impl CosignerRole {
    /// Its byte in `xslms1:` messages.
    pub fn to_wire(self) -> u8 {
        match self {
            Self::Desktop => 0,
            Self::Phone => 1,
            Self::OfflineBackup => 2,
            Self::Other => 3,
        }
    }

    /// Read it from its `xslms1:` byte.
    pub fn from_wire(v: u8) -> Result<Self, String> {
        Ok(match v {
            0 => Self::Desktop,
            1 => Self::Phone,
            2 => Self::OfflineBackup,
            3 => Self::Other,
            _ => return Err(format!("unknown cosigner role {v}")),
        })
    }

    /// Its name in `.scruple-vault.json`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Phone => "phone",
            Self::OfflineBackup => "offline_backup",
            Self::Other => "other",
        }
    }

    /// Read it from its name in `.scruple-vault.json`.
    pub fn from_name(s: &str) -> Result<Self, String> {
        Ok(match s {
            "desktop" => Self::Desktop,
            "phone" => Self::Phone,
            "offline_backup" => Self::OfflineBackup,
            "other" => Self::Other,
            _ => return Err(format!("unknown cosigner role {s:?}")),
        })
    }
}

/// One cosigner of a vault: their public keys, never their seed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cosigner {
    /// Device kind.
    pub role: CosignerRole,
    /// Display name.
    pub label: String,
    /// Keys `0..pool_size`.
    pub pool: Vec<[u8; PK_LEN]>,
    /// Extra keys past the pool, kept so a paper backup cosigner can extend it later.
    pub reserve: Vec<[u8; PK_LEN]>,
}

/// A validated vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vault {
    /// Display name.
    pub name: String,
    /// Signatures needed to spend.
    pub threshold: u8,
    /// HD account the cosigners derive their pools from.
    pub account: u32,
    /// Cosigners, sorted by their key 0.
    pub cosigners: Vec<Cosigner>,
}

/// Check a vault or cosigner label as Scruple does: at most 32 bytes, no control characters.
pub fn check_label(label: &str) -> Result<(), String> {
    if label.len() > MAX_LABEL_BYTES {
        return Err(format!(
            "label {label:?} is longer than {MAX_LABEL_BYTES} bytes"
        ));
    }
    if label.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("labels can't contain control characters".into());
    }
    Ok(())
}

impl Vault {
    /// Check and build a vault, sorting the cosigners by key 0 as Scruple does.
    pub fn new(
        name: String,
        threshold: u8,
        account: u32,
        mut cosigners: Vec<Cosigner>,
    ) -> Result<Self, String> {
        let n = cosigners.len();
        if n == 0 || n > MAX_MULTISIG_KEYS {
            return Err(format!(
                "a vault needs 1 to {MAX_MULTISIG_KEYS} cosigners, not {n}"
            ));
        }
        if threshold == 0 || usize::from(threshold) > n {
            return Err(format!(
                "a {n}-cosigner vault can't need {threshold} signatures"
            ));
        }
        check_label(&name)?;
        let pool = cosigners[0].pool.len();
        if pool == 0 || pool > MAX_VAULT_POOL_SIZE {
            return Err(format!("vault pool size {pool} is out of range"));
        }
        for c in &cosigners {
            check_label(&c.label)?;
            if c.pool.len() != pool {
                return Err("the cosigners' key pools differ in size".into());
            }
            if pool + c.reserve.len() > MAX_VAULT_POOL_SIZE {
                return Err("a cosigner's pool and reserve are too large".into());
            }
        }
        cosigners.sort_by_key(|c| c.pool[0]);
        for i in 0..pool {
            let mut keys: Vec<&[u8; PK_LEN]> = cosigners.iter().map(|c| &c.pool[i]).collect();
            keys.sort();
            if keys.windows(2).any(|w| w[0] == w[1]) {
                return Err(format!("two cosigners share a key at index {i}"));
            }
        }
        Ok(Self {
            name,
            threshold,
            account,
            cosigners,
        })
    }

    /// Number of addresses: 1 for a legacy single-address vault, usually 500.
    pub fn pool_size(&self) -> u32 {
        self.cosigners[0].pool.len() as u32
    }

    /// Every cosigner's key at `index`, sorted, as the multisig authorization lists them.
    pub fn pubkeys_at(&self, index: u32) -> Vec<[u8; PK_LEN]> {
        let mut keys: Vec<[u8; PK_LEN]> = self
            .cosigners
            .iter()
            .map(|c| c.pool[index as usize])
            .collect();
        keys.sort();
        keys
    }

    /// The address hash at `index` (address version 2).
    pub fn addr_hash_at(&self, index: u32) -> Hash32 {
        address_hash_v2(self.threshold, &self.pubkeys_at(index))
    }

    /// The vault's identity: its address hash at index 0.
    pub fn id(&self) -> Hash32 {
        self.addr_hash_at(0)
    }

    /// The `XXXX-XXXX` code every cosigner compares to be sure they hold the same vault.
    pub fn security_code(&self, network: Network) -> String {
        let mut data = vec![
            network_to_wire(network),
            self.threshold,
            self.cosigners.len() as u8,
        ];
        data.extend_from_slice(&self.id());
        let fp = blake3_domain(FINGERPRINT_DOMAIN, &data);
        let hi = u32::from_be_bytes([fp[0], fp[1], fp[2], fp[3]]) % 10_000;
        let lo = u32::from_be_bytes([fp[4], fp[5], fp[6], fp[7]]) % 10_000;
        format!("{hi:04}-{lo:04}")
    }

    /// The checksum in a `.scruple-vault.json` backup. It covers every key but no names.
    pub fn backup_checksum(&self, network: Network) -> Hash32 {
        let mut h = blake3::Hasher::new();
        h.update(BACKUP_DOMAIN);
        h.update(&[network_to_wire(network)]);
        h.update(&[self.threshold]);
        h.update(&self.account.to_le_bytes());
        h.update(&(self.cosigners.len() as u32).to_le_bytes());
        h.update(&self.pool_size().to_le_bytes());
        for c in &self.cosigners {
            for pk in &c.pool {
                h.update(pk);
            }
            h.update(&(c.reserve.len() as u32).to_le_bytes());
            for pk in &c.reserve {
                h.update(pk);
            }
        }
        *h.finalize().as_bytes()
    }

    /// Encode as an `xslms1:v:` message with this session id.
    pub fn to_xslms(&self, network: Network, session_id: [u8; 8]) -> String {
        let pooled = self.account != 0
            || self.pool_size() > 1
            || self.cosigners.iter().any(|c| !c.reserve.is_empty());
        let mut body = vec![
            if pooled {
                XSLMS_VERSION_POOL
            } else {
                XSLMS_VERSION
            },
            network_to_wire(network),
        ];
        body.extend_from_slice(&session_id);
        body.push(self.threshold);
        body.push(self.cosigners.len() as u8);
        write_label(&mut body, &self.name);
        if pooled {
            body.extend_from_slice(&self.account.to_le_bytes());
            body.extend_from_slice(&(self.pool_size() as u16).to_le_bytes());
        }
        for c in &self.cosigners {
            body.push(c.role.to_wire());
            write_label(&mut body, &c.label);
            for pk in &c.pool {
                body.extend_from_slice(pk);
            }
            if pooled {
                body.extend_from_slice(&(c.reserve.len() as u16).to_le_bytes());
                for pk in &c.reserve {
                    body.extend_from_slice(pk);
                }
            }
        }
        wrap(b'v', body)
    }

    /// Decode an `xslms1:v:` message, checking its integrity tag.
    pub fn from_xslms(message: &str) -> Result<(Network, Self), String> {
        Self::from_xslms_session(message).map(|(network, _, vault)| (network, vault))
    }

    /// Decode an `xslms1:v:` message, also returning the session id of the setup that made it.
    pub fn from_xslms_session(message: &str) -> Result<(Network, [u8; 8], Self), String> {
        let body = unwrap(message.trim(), b'v')?;
        let mut r = Bytes(&body);
        let version = r.u8()?;
        if version != XSLMS_VERSION && version != XSLMS_VERSION_POOL {
            return Err(format!("unsupported vault message version {version}"));
        }
        let network = network_from_wire(r.u8()?)?;
        let session: [u8; 8] = r.take(8)?.try_into().expect("8 bytes");
        let threshold = r.u8()?;
        let n = r.u8()?;
        if n == 0 || usize::from(n) > MAX_MULTISIG_KEYS {
            return Err(format!("a vault can't have {n} cosigners"));
        }
        let name = r.label()?;
        let (account, pool) = if version == XSLMS_VERSION_POOL {
            let account = u32::from_le_bytes(r.take(4)?.try_into().expect("4 bytes"));
            let pool = usize::from(u16::from_le_bytes(r.take(2)?.try_into().expect("2 bytes")));
            if pool == 0 || pool > MAX_VAULT_POOL_SIZE {
                return Err(format!("vault pool size {pool} is out of range"));
            }
            (account, pool)
        } else {
            (0, 1)
        };
        let mut cosigners = Vec::with_capacity(usize::from(n));
        for _ in 0..n {
            let role = CosignerRole::from_wire(r.u8()?)?;
            let label = r.label()?;
            let keys = |r: &mut Bytes<'_>, count: usize| -> Result<Vec<[u8; PK_LEN]>, String> {
                (0..count)
                    .map(|_| Ok(r.take(PK_LEN)?.try_into().expect("PK_LEN bytes")))
                    .collect()
            };
            let pool_keys = keys(&mut r, pool)?;
            let reserve = if version == XSLMS_VERSION_POOL {
                let count = usize::from(u16::from_le_bytes(r.take(2)?.try_into().expect("2")));
                if pool + count > MAX_VAULT_POOL_SIZE {
                    return Err("a cosigner's pool and reserve are too large".into());
                }
                keys(&mut r, count)?
            } else {
                Vec::new()
            };
            cosigners.push(Cosigner {
                role,
                label,
                pool: pool_keys,
                reserve,
            });
        }
        if !r.0.is_empty() {
            return Err("the vault message has trailing bytes".into());
        }
        if cosigners.windows(2).any(|w| w[0].pool[0] >= w[1].pool[0]) {
            return Err("the vault message's cosigners aren't sorted".into());
        }
        Ok((
            network,
            session,
            Self::new(name, threshold, account, cosigners)?,
        ))
    }

    /// Check that every key in the vault, reserves included, is a genuine SQIsign key, as
    /// Scruple does before it saves a vault. Takes about a millisecond a key.
    pub fn check_keys(&self) -> Result<(), String> {
        for c in &self.cosigners {
            if !c
                .pool
                .iter()
                .chain(&c.reserve)
                .all(crate::check::valid_pubkey)
            {
                return Err(format!(
                    "cosigner {:?} has a key that isn't a real SQIsign key",
                    c.label
                ));
            }
        }
        Ok(())
    }
}

/// A network's byte in `xslms1:` messages and vault checks.
pub fn network_to_wire(network: Network) -> u8 {
    match network {
        Network::Mainnet => 0,
        Network::Testnet => 1,
        Network::Devnet => 2,
    }
}

/// The network a byte in an `xslms1:` message names.
pub fn network_from_wire(v: u8) -> Result<Network, String> {
    Ok(match v {
        0 => Network::Mainnet,
        1 => Network::Testnet,
        2 => Network::Devnet,
        _ => return Err(format!("unknown network {v} in the message")),
    })
}

pub(crate) fn write_label(out: &mut Vec<u8>, label: &str) {
    out.push(label.len() as u8);
    out.extend_from_slice(label.as_bytes());
}

pub(crate) struct Bytes<'a>(pub(crate) &'a [u8]);

impl Bytes<'_> {
    pub(crate) fn take(&mut self, n: usize) -> Result<&[u8], String> {
        if self.0.len() < n {
            return Err("the message is cut short".into());
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().expect("2 bytes"),
        ))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    pub(crate) fn key(&mut self) -> Result<[u8; PK_LEN], String> {
        Ok(self.take(PK_LEN)?.try_into().expect("PK_LEN bytes"))
    }

    pub(crate) fn label(&mut self) -> Result<String, String> {
        let n = usize::from(self.u8()?);
        if n > MAX_LABEL_BYTES {
            return Err(format!("a label is longer than {MAX_LABEL_BYTES} bytes"));
        }
        let s = std::str::from_utf8(self.take(n)?)
            .map_err(|_| "a label isn't valid UTF-8".to_string())?
            .to_string();
        check_label(&s)?;
        Ok(s)
    }
}

fn tag(kind: u8, body: &[u8]) -> [u8; 8] {
    let mut h = blake3::Hasher::new();
    h.update(QR_TAG_DOMAIN);
    h.update(&[kind]);
    h.update(body);
    h.finalize().as_bytes()[..8].try_into().expect("8 bytes")
}

/// `xslms1:<kind>:<base64url(body || tag)>`.
pub fn wrap(kind: u8, mut body: Vec<u8>) -> String {
    let t = tag(kind, &body);
    body.extend_from_slice(&t);
    format!("xslms1:{}:{}", kind as char, base64url_encode(&body))
}

/// The body of an `xslms1:<kind>:` message, after checking its tag. The prefix and kind may be in
/// either case, as Scruple allows, since QR scanners sometimes upper-case them.
pub fn unwrap(message: &str, kind: u8) -> Result<Vec<u8>, String> {
    let mut parts = message.splitn(3, ':');
    let (Some(prefix), Some(k), Some(payload)) = (parts.next(), parts.next(), parts.next()) else {
        return Err("not an xslms1: message".into());
    };
    if !prefix.eq_ignore_ascii_case("xslms1") {
        return Err("not an xslms1: message".into());
    }
    if !(k.len() == 1 && k.as_bytes()[0].eq_ignore_ascii_case(&kind)) {
        if k.eq_ignore_ascii_case("c") {
            return Err("this is one frame of an animated QR code, which Electuary can't read: ask for the payment as text or a file".into());
        }
        return Err(format!(
            "expected an xslms1:{}: message, got xslms1:{k}:",
            kind as char
        ));
    }
    let mut body = base64url_decode(payload)?;
    if body.len() < 8 {
        return Err("the message is cut short".into());
    }
    let t = body.split_off(body.len() - 8);
    if t != tag(kind, &body) {
        return Err("the message is damaged: its check doesn't match".into());
    }
    Ok(body)
}

const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64url without padding (RFC 4648 section 5).
pub fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(B64URL[(n >> (18 - 6 * i) & 0x3f) as usize] as char);
        }
    }
    out
}

/// Decode base64url without padding, refusing anything Scruple would refuse: padding,
/// whitespace, other characters and stray bits at the end.
pub fn base64url_decode(s: &str) -> Result<Vec<u8>, String> {
    const INVALID: u8 = 0xff;
    const TABLE: [u8; 256] = {
        let mut t = [INVALID; 256];
        let mut i = 0;
        while i < 64 {
            t[B64URL[i] as usize] = i as u8;
            i += 1;
        }
        t
    };
    let input = s.as_bytes();
    if input.len() % 4 == 1 {
        return Err("invalid base64url length".into());
    }
    // It may hold a seed, so what was read before an error is wiped.
    let mut out = Zeroizing::new(Vec::with_capacity(input.len() / 4 * 3 + 2));
    for chunk in input.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            let v = TABLE[c as usize];
            if v == INVALID {
                return Err(format!("invalid base64url character {:?}", c as char));
            }
            n |= u32::from(v) << (18 - 6 * i);
        }
        let bytes = chunk.len() - 1;
        // Bits the characters carry beyond the whole bytes must be zero.
        let used_from = 24 - 6 * chunk.len();
        let bytes_from = 24 - 8 * bytes;
        let spare = ((1u32 << bytes_from) - 1) & !((1u32 << used_from) - 1);
        if n & spare != 0 {
            return Err("non-canonical base64url ending".into());
        }
        for i in 0..bytes {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Ok(std::mem::take(&mut *out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_round_trips_and_is_strict() {
        for len in 0..10 {
            let data: Vec<u8> = (0..len).map(|i| (i * 37 + 5) as u8).collect();
            let s = base64url_encode(&data);
            assert!(!s.contains('='));
            assert_eq!(base64url_decode(&s).unwrap(), data);
        }
        assert_eq!(base64url_encode(b"\xff\xfe"), "__4");
        assert!(base64url_decode("__5").is_err()); // stray bits
        assert!(base64url_decode("AA==").is_err());
        assert!(base64url_decode("A").is_err());
        assert!(base64url_decode("AB C").is_err());
    }

    #[test]
    fn vault_messages_round_trip_and_catch_damage() {
        let key = |b: u8| [b; PK_LEN];
        let cosigners = vec![
            Cosigner {
                role: CosignerRole::Phone,
                label: "phone".into(),
                pool: vec![key(9), key(8)],
                reserve: vec![],
            },
            Cosigner {
                role: CosignerRole::Desktop,
                label: "pc".into(),
                pool: vec![key(1), key(2)],
                reserve: vec![key(3)],
            },
        ];
        let vault = Vault::new("Savings".into(), 2, 0, cosigners).unwrap();
        assert_eq!(vault.cosigners[0].label, "pc");
        let msg = vault.to_xslms(Network::Testnet, [7; 8]);
        let (net, back) = Vault::from_xslms(&msg).unwrap();
        assert_eq!((net, &back), (Network::Testnet, &vault));
        let mut bad = msg.into_bytes();
        let last = bad.len() - 5;
        bad[last] = if bad[last] == b'A' { b'B' } else { b'A' };
        assert!(Vault::from_xslms(std::str::from_utf8(&bad).unwrap()).is_err());
    }
}
