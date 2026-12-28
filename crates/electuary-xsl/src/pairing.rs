//! Making a vault together, matching Scruple's wallet.
//!
//! The creator sends an invite (`xslms1:i:`): the vault's shape, the HD account to use and the
//! creator's key 0. Each joiner derives its pool of keys at that account and replies with them
//! (`xslms1:r:`), signing with its key 0 to prove it holds it. The creator checks every reply,
//! builds the vault and sends it back as `xslms1:v:` (see [`crate::vault`]). Nothing the creator
//! sends is signed, so everyone compares the vault's security code before trusting it.

use std::net::Ipv4Addr;

use rand_core::{CryptoRng, RngCore};

use crate::check::{valid_pubkey, verify_signature};
use crate::keys::KeyPair;
use crate::params::Network;
use crate::types::{blake3_domain, MAX_MULTISIG_KEYS, PK_LEN, SIG_LEN};
use crate::vault::{
    check_label, network_from_wire, network_to_wire, unwrap, wrap, write_label, Bytes, Cosigner,
    CosignerRole, MAX_VAULT_POOL_SIZE, XSLMS_VERSION, XSLMS_VERSION_NAMED, XSLMS_VERSION_POOL,
};
use crate::Hash32;

const POP_DOMAIN: &[u8] = b"scruple-ms-pop-v1";
const POP_POOL_DOMAIN: &[u8] = b"scruple-ms-pop-v2";
const POP_NAMED_DOMAIN: &[u8] = b"scruple-ms-pop-v3";
const MAX_CALLBACK_URL_BYTES: usize = 64;

/// An invitation to join a vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    /// Ties the replies to this setup. Never zero.
    pub session: [u8; 8],
    /// Signatures the vault will need.
    pub threshold: u8,
    /// Cosigners it will have, the creator included.
    pub total: u8,
    /// The vault's name.
    pub name: String,
    /// The creator's device kind.
    pub role: CosignerRole,
    /// The creator's name.
    pub label: String,
    /// The creator's key 0 at `account`.
    pub key0: [u8; PK_LEN],
    /// Where Scruple's wallet listens for replies on a local network. Electuary never uses it.
    pub callback: Option<String>,
    /// HD account every cosigner derives its pool from.
    pub account: u32,
    /// Keys in each cosigner's pool: the vault's number of addresses.
    pub pool_size: u16,
}

impl Invite {
    /// Check it as Scruple does.
    pub fn check(&self) -> Result<(), String> {
        if self.session == [0; 8] {
            return Err("the invite has no session id".into());
        }
        if self.total == 0 || usize::from(self.total) > MAX_MULTISIG_KEYS {
            return Err(format!(
                "a vault needs 1 to {MAX_MULTISIG_KEYS} cosigners, not {}",
                self.total
            ));
        }
        if self.threshold == 0 || self.threshold > self.total {
            return Err(format!(
                "a {}-cosigner vault can't need {} signatures",
                self.total, self.threshold
            ));
        }
        if self.pool_size == 0 || usize::from(self.pool_size) > MAX_VAULT_POOL_SIZE {
            return Err(format!("pool size {} is out of range", self.pool_size));
        }
        check_label(&self.name)?;
        check_label(&self.label)?;
        if let Some(url) = &self.callback {
            check_callback(url)?;
        }
        Ok(())
    }

    /// Encode as an `xslms1:i:` message.
    pub fn to_xslms(&self, network: Network) -> Result<String, String> {
        self.check()?;
        let pooled = self.account != 0 || self.pool_size > 1;
        let mut body = vec![
            if pooled {
                XSLMS_VERSION_POOL
            } else {
                XSLMS_VERSION
            },
            network_to_wire(network),
        ];
        body.extend_from_slice(&self.session);
        body.push(self.threshold);
        body.push(self.total);
        write_label(&mut body, &self.name);
        body.push(self.role.to_wire());
        write_label(&mut body, &self.label);
        body.extend_from_slice(&self.key0);
        let url = self.callback.as_deref().unwrap_or("");
        body.push(url.len() as u8);
        body.extend_from_slice(url.as_bytes());
        if pooled {
            body.extend_from_slice(&self.account.to_le_bytes());
            body.extend_from_slice(&self.pool_size.to_le_bytes());
        }
        Ok(wrap(b'i', body))
    }

    /// Decode an `xslms1:i:` message, checking its integrity tag and contents.
    pub fn from_xslms(message: &str) -> Result<(Network, Self), String> {
        let body = unwrap(message.trim(), b'i')?;
        let mut r = Bytes(&body);
        let version = r.u8()?;
        if version != XSLMS_VERSION && version != XSLMS_VERSION_POOL {
            return Err(format!("unsupported invite version {version}"));
        }
        let network = network_from_wire(r.u8()?)?;
        let session = r.take(8)?.try_into().expect("8 bytes");
        let threshold = r.u8()?;
        let total = r.u8()?;
        let name = r.label()?;
        let role = CosignerRole::from_wire(r.u8()?)?;
        let label = r.label()?;
        let key0 = r.key()?;
        let url_len = usize::from(r.u8()?);
        if url_len > MAX_CALLBACK_URL_BYTES {
            return Err("the invite's callback address is too long".into());
        }
        let callback = match url_len {
            0 => None,
            n => Some(
                std::str::from_utf8(r.take(n)?)
                    .map_err(|_| "the invite's callback address isn't text".to_string())?
                    .to_string(),
            ),
        };
        let (account, pool_size) = if version == XSLMS_VERSION_POOL {
            (r.u32()?, r.u16()?)
        } else {
            (0, 1)
        };
        if !r.0.is_empty() {
            return Err("the invite has trailing bytes".into());
        }
        let invite = Self {
            session,
            threshold,
            total,
            name,
            role,
            label,
            key0,
            callback,
            account,
            pool_size,
        };
        invite.check()?;
        Ok((network, invite))
    }
}

/// Scruple only accepts `http://<private IPv4>:<port of 1024 or more>/pair`, written exactly so.
fn check_callback(url: &str) -> Result<(), String> {
    let bad = || Err::<(), String>("the invite's callback address isn't one Scruple allows".into());
    if url.len() > MAX_CALLBACK_URL_BYTES {
        return bad();
    }
    let Some(host_port) = url
        .strip_prefix("http://")
        .and_then(|r| r.strip_suffix("/pair"))
    else {
        return bad();
    };
    let Some((ip, port)) = host_port.split_once(':') else {
        return bad();
    };
    let (Ok(ip), Ok(port)) = (ip.parse::<Ipv4Addr>(), port.parse::<u16>()) else {
        return bad();
    };
    let [a, b, _, _] = ip.octets();
    let private = a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168);
    if !private || port < 1024 || url != format!("http://{ip}:{port}/pair") {
        return bad();
    }
    Ok(())
}

/// A joiner's reply to an invite: its pool of keys, and proof that it holds key 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The invite's session id.
    pub session: [u8; 8],
    /// The joiner's device kind.
    pub role: CosignerRole,
    /// The joiner's name.
    pub label: String,
    /// Keys `0..pool_size` at the invite's account.
    pub pool: Vec<[u8; PK_LEN]>,
    /// Whether the proof also covers `role` and `label`, as in version 3 replies. In older ones
    /// only the keys are proven, and whoever carried the reply could have changed the rest.
    pub named: bool,
    /// Key 0's signature over [`Response::pop_digest`], or [`Response::pop_digest_named`] if
    /// `named`.
    pub pop: [u8; SIG_LEN],
}

impl Response {
    /// What key 0 signs: the network, the session, the creator's key 0, the joiner's key 0 and,
    /// for a pool of more than one key, the pool's size and a hash of the rest of it. `pool`
    /// must not be empty.
    pub fn pop_digest(
        network: Network,
        session: &[u8; 8],
        creator_key0: &[u8; PK_LEN],
        pool: &[[u8; PK_LEN]],
    ) -> Hash32 {
        let mut data = vec![network_to_wire(network)];
        data.extend_from_slice(session);
        data.extend_from_slice(creator_key0);
        data.extend_from_slice(&pool[0]);
        if pool.len() == 1 {
            return blake3_domain(POP_DOMAIN, &data);
        }
        let mut h = blake3::Hasher::new();
        for pk in &pool[1..] {
            h.update(pk);
        }
        data.extend_from_slice(&(pool.len() as u16).to_le_bytes());
        data.extend_from_slice(h.finalize().as_bytes());
        blake3_domain(POP_POOL_DOMAIN, &data)
    }

    /// What key 0 signs in a version 3 reply: as [`Response::pop_digest`], with the joiner's
    /// device kind and name after its key 0, and the pool's size and hash even for a single key.
    /// `pool` must not be empty.
    pub fn pop_digest_named(
        network: Network,
        session: &[u8; 8],
        creator_key0: &[u8; PK_LEN],
        role: CosignerRole,
        label: &str,
        pool: &[[u8; PK_LEN]],
    ) -> Hash32 {
        let mut data = vec![network_to_wire(network)];
        data.extend_from_slice(session);
        data.extend_from_slice(creator_key0);
        data.extend_from_slice(&pool[0]);
        data.push(role.to_wire());
        // Scruple trims the name before it signs or checks it.
        write_label(&mut data, label.trim());
        let mut h = blake3::Hasher::new();
        for pk in &pool[1..] {
            h.update(pk);
        }
        data.extend_from_slice(&(pool.len() as u16).to_le_bytes());
        data.extend_from_slice(h.finalize().as_bytes());
        blake3_domain(POP_NAMED_DOMAIN, &data)
    }

    /// Reply to `invite` with `pool`, signing with `key0`, which must be the pool's first key.
    ///
    /// This makes a version 1 or 2 reply, not a version 3 one: Scruple up to 0.1.1 and Electuary
    /// up to 0.5.1 can't read version 3, while newer ones still take the older versions.
    pub fn new(
        network: Network,
        invite: &Invite,
        role: CosignerRole,
        label: String,
        pool: Vec<[u8; PK_LEN]>,
        key0: &KeyPair,
        rng: &mut (impl RngCore + CryptoRng),
    ) -> Result<Self, String> {
        invite.check()?;
        check_label(&label)?;
        if pool.len() != usize::from(invite.pool_size) || pool[0] != key0.pubkey {
            return Err("the pool doesn't match the invite or the signing key".into());
        }
        let digest = Self::pop_digest(network, &invite.session, &invite.key0, &pool);
        let pop = key0.sign(&digest, rng)?;
        Ok(Self {
            session: invite.session,
            role,
            label,
            pool,
            named: false,
            pop,
        })
    }

    /// Check a reply against the invite it answers, as Scruple's wallet does: same session,
    /// a full pool of genuine keys, and a valid proof from key 0.
    pub fn verify(&self, network: Network, invite: &Invite) -> Result<(), String> {
        invite.check()?;
        if self.session != invite.session {
            return Err("that reply is to a different invite".into());
        }
        if self.pool.len() != usize::from(invite.pool_size) {
            return Err(format!(
                "that reply has {} keys, but the invite asked for {}",
                self.pool.len(),
                invite.pool_size
            ));
        }
        if let Some(i) = self.pool.iter().position(|pk| !valid_pubkey(pk)) {
            return Err(format!("key {i} in that reply isn't a real SQIsign key"));
        }
        let digest = if self.named {
            Self::pop_digest_named(
                network,
                &self.session,
                &invite.key0,
                self.role,
                &self.label,
                &self.pool,
            )
        } else {
            Self::pop_digest(network, &self.session, &invite.key0, &self.pool)
        };
        if !verify_signature(&self.pool[0], &digest, &self.pop) {
            return Err("that reply's proof of key ownership doesn't check out".into());
        }
        Ok(())
    }

    /// This joiner as a vault cosigner.
    pub fn cosigner(&self) -> Cosigner {
        Cosigner {
            role: self.role,
            label: self.label.clone(),
            pool: self.pool.clone(),
            reserve: Vec::new(),
        }
    }

    /// Encode as an `xslms1:r:` message.
    pub fn to_xslms(&self, network: Network) -> Result<String, String> {
        check_label(&self.label)?;
        if self.pool.is_empty() || self.pool.len() > MAX_VAULT_POOL_SIZE {
            return Err(format!("pool size {} is out of range", self.pool.len()));
        }
        let version = match (self.named, self.pool.len()) {
            (true, _) => XSLMS_VERSION_NAMED,
            (false, 1) => XSLMS_VERSION,
            (false, _) => XSLMS_VERSION_POOL,
        };
        let mut body = vec![version, network_to_wire(network)];
        body.extend_from_slice(&self.session);
        body.push(self.role.to_wire());
        write_label(&mut body, &self.label);
        body.extend_from_slice(&self.pool[0]);
        body.extend_from_slice(&self.pop);
        if version != XSLMS_VERSION {
            body.extend_from_slice(&((self.pool.len() - 1) as u16).to_le_bytes());
            for pk in &self.pool[1..] {
                body.extend_from_slice(pk);
            }
        }
        Ok(wrap(b'r', body))
    }

    /// Decode an `xslms1:r:` message, checking its integrity tag. Call [`Response::verify`]
    /// before trusting it.
    pub fn from_xslms(message: &str) -> Result<(Network, Self), String> {
        let body = unwrap(message.trim(), b'r')?;
        let mut r = Bytes(&body);
        let version = r.u8()?;
        if ![XSLMS_VERSION, XSLMS_VERSION_POOL, XSLMS_VERSION_NAMED].contains(&version) {
            return Err(format!("unsupported reply version {version}"));
        }
        let network = network_from_wire(r.u8()?)?;
        let session: [u8; 8] = r.take(8)?.try_into().expect("8 bytes");
        if session == [0; 8] {
            return Err("the reply has no session id".into());
        }
        let role = CosignerRole::from_wire(r.u8()?)?;
        let label = r.label()?;
        let mut pool = vec![r.key()?];
        let pop = r.take(SIG_LEN)?.try_into().expect("SIG_LEN bytes");
        if version != XSLMS_VERSION {
            let extra = usize::from(r.u16()?);
            if 1 + extra > MAX_VAULT_POOL_SIZE {
                return Err(format!("pool size {} is out of range", 1 + extra));
            }
            if r.0.len() != extra * PK_LEN {
                return Err("the reply's length doesn't match its pool size".into());
            }
            for _ in 0..extra {
                pool.push(r.key()?);
            }
        }
        if !r.0.is_empty() {
            return Err("the reply has trailing bytes".into());
        }
        Ok((
            network,
            Self {
                session,
                role,
                label,
                pool,
                named: version == XSLMS_VERSION_NAMED,
                pop,
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::MasterSeed;
    use rand_chacha::ChaCha20Rng;
    use rand_core::SeedableRng;

    #[test]
    fn invites_and_replies_round_trip_and_verify() {
        let a = MasterSeed::from_bytes([1; 64]);
        let b = MasterSeed::from_bytes([2; 64]);
        let invite = Invite {
            session: [5; 8],
            threshold: 2,
            total: 2,
            name: "Savings".into(),
            role: CosignerRole::Desktop,
            label: "pc".into(),
            key0: a.vault_key_at(3, 0).pubkey,
            callback: Some("http://192.168.1.20:18334/pair".into()),
            account: 3,
            pool_size: 3,
        };
        let msg = invite.to_xslms(Network::Devnet).unwrap();
        assert_eq!(
            Invite::from_xslms(&msg).unwrap(),
            (Network::Devnet, invite.clone())
        );

        let pool = b.vault_pool(3, 3, &|_| {});
        assert_eq!(pool[2], b.vault_key_at(3, 2).pubkey);
        let mut rng = ChaCha20Rng::from_seed([9; 32]);
        let key0 = b.vault_key_at(3, 0);
        let reply = Response::new(
            Network::Devnet,
            &invite,
            CosignerRole::Phone,
            "phone".into(),
            pool,
            &key0,
            &mut rng,
        )
        .unwrap();
        let msg = reply.to_xslms(Network::Devnet).unwrap();
        let (net, back) = Response::from_xslms(&msg).unwrap();
        assert_eq!((net, &back), (Network::Devnet, &reply));
        back.verify(Network::Devnet, &invite).unwrap();
        assert!(back.verify(Network::Testnet, &invite).is_err());

        // A swapped key breaks the proof; a junk key fails the curve check.
        let mut swapped = back.clone();
        swapped.pool[2] = a.vault_key_at(3, 2).pubkey;
        assert!(swapped.verify(Network::Devnet, &invite).is_err());
        let mut junk = back.clone();
        junk.pool[1] = [0x11; PK_LEN];
        assert!(junk
            .verify(Network::Devnet, &invite)
            .unwrap_err()
            .contains("real"));

        let mut other = invite.clone();
        other.callback = Some("http://8.8.8.8:18334/pair".into());
        assert!(other.to_xslms(Network::Devnet).is_err());
    }

    /// Version 3 replies made by Scruple's own code (commit e9ea86a), with one key and with three,
    /// from the seed `[2; 64]` to an invite from the seed `[1; 64]`.
    #[test]
    fn scruples_named_replies_verify() {
        let a = MasterSeed::from_bytes([1; 64]);
        let b = MasterSeed::from_bytes([2; 64]);
        let messages = include_str!("../tests/data/named-replies.txt");
        for (msg, pool_size) in messages.lines().zip([1u16, 3]) {
            let invite = Invite {
                session: [5; 8],
                threshold: 2,
                total: 2,
                name: "Savings".into(),
                role: CosignerRole::Desktop,
                label: "pc".into(),
                key0: a.vault_key_at(3, 0).pubkey,
                callback: None,
                account: 3,
                pool_size,
            };
            let (net, reply) = Response::from_xslms(msg).unwrap();
            assert_eq!(net, Network::Devnet);
            assert!(reply.named);
            assert_eq!(reply.role, CosignerRole::Phone);
            assert_eq!(reply.label, "phone");
            assert_eq!(reply.pool, b.vault_pool(3, u32::from(pool_size), &|_| {}));
            reply.verify(net, &invite).unwrap();
            assert_eq!(reply.to_xslms(net).unwrap(), msg);

            // The name and device kind are covered too, and can't be freed by calling it older.
            let mut renamed = reply.clone();
            renamed.label = "laptop".into();
            assert!(renamed.verify(net, &invite).is_err());
            let mut other_kind = reply.clone();
            other_kind.role = CosignerRole::OfflineBackup;
            assert!(other_kind.verify(net, &invite).is_err());
            let mut older = reply.clone();
            older.named = false;
            assert!(older.verify(net, &invite).is_err());
        }
    }

    #[test]
    fn curve_check_tells_real_keys_from_junk() {
        let seed = MasterSeed::from_bytes([7; 64]);
        let pk = seed.key_at(0).pubkey;
        assert!(valid_pubkey(&pk));
        let mut bad_hint = pk;
        bad_hint[PK_LEN - 1] ^= 1;
        assert!(!valid_pubkey(&bad_hint));
        assert!(!valid_pubkey(&[0xff; PK_LEN]));
        let mut text = [0u8; PK_LEN];
        text[..24].copy_from_slice(b"arbitrary-inscription-ok");
        assert!(!valid_pubkey(&text));
        // The base curve with hint 0 is a genuine key, as Scruple agrees.
        assert!(valid_pubkey(&[0; PK_LEN]));
    }
}
