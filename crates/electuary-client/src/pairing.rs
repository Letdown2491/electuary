//! Making a vault with other cosigners: Scruple's invite, reply and final-vault handshake (see
//! [`electuary_xsl::pairing`]), with the wallet's half of it kept in its state between steps.

use electuary_xsl::keys::MasterSeed;
use electuary_xsl::pairing::{Invite, Response};
use electuary_xsl::params::Network;
use electuary_xsl::vault::{check_label, CosignerRole, Vault, MAX_VAULT_POOL_SIZE};
use rand_core::{CryptoRng, RngCore};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::state::WalletState;
use crate::vault::{find_me, parse_vault_session};
use crate::Error;

/// A vault this wallet is making, waiting for the other cosigners to reply.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Setup {
    /// The invite sent out, as an `xslms1:i:` message.
    #[serde(with = "as_invite")]
    pub invite: Invite,
    /// The replies so far, this wallet's own first, as `xslms1:r:` messages.
    #[serde(with = "as_replies")]
    pub replies: Vec<Response>,
}

/// An invite this wallet replied to, kept until the creator sends the finished vault.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Join {
    /// The invite, as an `xslms1:i:` message.
    #[serde(with = "as_invite")]
    pub invite: Invite,
    /// This wallet's reply, as an `xslms1:r:` message, so it can be sent again.
    #[serde(with = "as_reply")]
    pub reply: Response,
}

// Stored messages carry a network byte that doesn't matter: the wallet has its own network.
mod as_invite {
    use super::*;

    pub fn serialize<S: Serializer>(v: &Invite, s: S) -> Result<S::Ok, S::Error> {
        v.to_xslms(Network::Mainnet)
            .map_err(serde::ser::Error::custom)?
            .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Invite, D::Error> {
        Invite::from_xslms(&String::deserialize(d)?)
            .map(|(_, i)| i)
            .map_err(serde::de::Error::custom)
    }
}

mod as_reply {
    use super::*;

    pub fn serialize<S: Serializer>(v: &Response, s: S) -> Result<S::Ok, S::Error> {
        v.to_xslms(Network::Mainnet)
            .map_err(serde::ser::Error::custom)?
            .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Response, D::Error> {
        Response::from_xslms(&String::deserialize(d)?)
            .map(|(_, r)| r)
            .map_err(serde::de::Error::custom)
    }
}

mod as_replies {
    use super::*;

    pub fn serialize<S: Serializer>(v: &[Response], s: S) -> Result<S::Ok, S::Error> {
        let msgs: Result<Vec<String>, String> =
            v.iter().map(|r| r.to_xslms(Network::Mainnet)).collect();
        msgs.map_err(serde::ser::Error::custom)?.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Response>, D::Error> {
        Vec::<String>::deserialize(d)?
            .iter()
            .map(|m| Response::from_xslms(m).map(|(_, r)| r))
            .collect::<Result<_, _>>()
            .map_err(serde::de::Error::custom)
    }
}

/// Every HD account this wallet already uses for a vault: those it cosigns, makes or joined.
fn accounts_in_use(state: &WalletState) -> Vec<u32> {
    let mut used: Vec<u32> = state
        .vaults
        .iter()
        .filter(|v| v.me.is_some())
        .map(|v| v.vault.account)
        .chain(state.setups.iter().map(|s| s.invite.account))
        .chain(state.joins.iter().map(|j| j.invite.account))
        .collect();
    used.sort_unstable();
    used.dedup();
    used
}

/// The account for a new vault this wallet makes: one no other vault of this wallet uses, so its
/// keys never show up in two vaults. Account 0 is skipped, since its key 0 is the wallet's own
/// first key.
pub fn next_account(state: &WalletState) -> u32 {
    accounts_in_use(state).last().map_or(1, |a| a + 1).max(1)
}

/// Whether another vault of this wallet already uses `account`. Joining an invite for it would
/// put the same keys in two vaults, so their payments could be linked.
pub fn account_in_use(state: &WalletState, account: u32) -> bool {
    accounts_in_use(state).contains(&account)
}

/// This wallet as a cosigner, the way the others will see it.
#[derive(Debug, Clone)]
pub struct Me {
    /// The kind of device the wallet runs on.
    pub role: CosignerRole,
    /// Its name, such as "Sam's phone".
    pub label: String,
}

/// What to make: the vault's shape and this wallet's part in it.
pub struct NewVault {
    /// The vault's name.
    pub name: String,
    /// Signatures it needs.
    pub threshold: u8,
    /// Cosigners it has, this wallet included.
    pub total: u8,
    /// This wallet as a cosigner.
    pub me: Me,
    /// Keys in each cosigner's pool: the vault's number of addresses.
    pub pool_size: u16,
}

/// Start making a vault: derive this wallet's pool at a fresh account and write the invite.
/// The setup is added to the wallet; returns its position in [`WalletState::setups`].
pub fn create(
    state: &mut WalletState,
    seed: &MasterSeed,
    network: Network,
    new: NewVault,
    progress: &(dyn Fn(u32) + Sync),
    rng: &mut (impl RngCore + CryptoRng),
) -> Result<usize, Error> {
    if new.total < 2 {
        return Err(Error::new("a vault needs at least 2 cosigners"));
    }
    if new.pool_size < 2 || usize::from(new.pool_size) > MAX_VAULT_POOL_SIZE {
        return Err(Error::new(format!(
            "the pool size must be 2 to {MAX_VAULT_POOL_SIZE}"
        )));
    }
    let account = next_account(state);
    let mut session = [0u8; 8];
    while session == [0; 8] {
        rng.fill_bytes(&mut session);
    }
    let key0 = seed.vault_key_at(account, 0);
    let invite = Invite {
        session,
        threshold: new.threshold,
        total: new.total,
        name: new.name,
        role: new.me.role,
        label: new.me.label.clone(),
        key0: key0.pubkey,
        callback: None,
        account,
        pool_size: new.pool_size,
    };
    invite.check().map_err(Error::new)?;
    let pool = seed.vault_pool(account, u32::from(new.pool_size), progress);
    let mine = Response::new(
        network,
        &invite,
        new.me.role,
        new.me.label,
        pool,
        &key0,
        rng,
    )
    .map_err(Error::new)?;
    state.setups.push(Setup {
        invite,
        replies: vec![mine],
    });
    Ok(state.setups.len() - 1)
}

/// What adding a reply did.
pub enum Added {
    /// The setup is waiting for more replies.
    Waiting {
        /// Position in [`WalletState::setups`].
        setup: usize,
        /// The cosigner who joined.
        label: String,
    },
    /// That was the last reply: the vault is made and added to the wallet.
    Done {
        /// Position in [`WalletState::vaults`].
        vault: usize,
        /// The finished vault, as an `xslms1:v:` message for every cosigner to import.
        message: String,
    },
}

/// Check a cosigner's reply and add it to the setup it answers. With the last reply in, the
/// vault is built and added to the wallet, and the setup is gone.
pub fn add_reply(
    state: &mut WalletState,
    seed: &MasterSeed,
    network: Network,
    text: &str,
) -> Result<Added, Error> {
    let text = text.trim();
    let (net, reply) = Response::from_xslms(text).map_err(Error::new)?;
    if net != network {
        return Err(Error::new(format!(
            "that reply is for {}, not {}",
            net.name(),
            network.name()
        )));
    }
    let s = state
        .setups
        .iter()
        .position(|s| s.invite.session == reply.session)
        .ok_or_else(|| Error::new("that reply isn't to any vault this wallet is making"))?;
    let setup = &state.setups[s];
    if setup.replies.iter().any(|r| r.pool[0] == reply.pool[0]) {
        return Err(Error::new(format!(
            "{:?} has already joined this vault",
            reply.label
        )));
    }
    reply.verify(network, &setup.invite).map_err(Error::new)?;
    for (i, pk) in reply.pool.iter().enumerate() {
        if setup.replies.iter().any(|r| r.pool[i] == *pk) {
            return Err(Error::new(format!(
                "that reply repeats another cosigner's key {i}"
            )));
        }
    }
    let label = reply.label.clone();
    state.setups[s].replies.push(reply);
    let setup = &state.setups[s];
    if setup.replies.len() < usize::from(setup.invite.total) {
        return Ok(Added::Waiting { setup: s, label });
    }
    // Build it before the setup goes, so a failure leaves the setup as it was.
    let vault = Vault::new(
        setup.invite.name.clone(),
        setup.invite.threshold,
        setup.invite.account,
        setup.replies.iter().map(Response::cosigner).collect(),
    );
    let vault = match vault {
        Ok(v) => v,
        Err(e) => {
            state.setups[s].replies.pop();
            return Err(Error::new(e));
        }
    };
    let message = vault.to_xslms(network, setup.invite.session);
    if let Err(e) = add_new_vault(state, vault, seed) {
        state.setups[s].replies.pop();
        return Err(e);
    }
    state.setups.remove(s);
    let v = state.vaults.len() - 1;
    Ok(Added::Done { vault: v, message })
}

/// Reply to an invite: derive this wallet's pool at the invite's account and sign the reply.
/// The invite is remembered, so the finished vault can be checked against it. Replying to the
/// same invite again gives the same reply. Returns the reply as an `xslms1:r:` message.
pub fn join(
    state: &mut WalletState,
    seed: &MasterSeed,
    network: Network,
    invite: &Invite,
    me: Me,
    progress: &(dyn Fn(u32) + Sync),
    rng: &mut (impl RngCore + CryptoRng),
) -> Result<String, Error> {
    if let Some(j) = state.joins.iter().find(|j| j.invite == *invite) {
        return j.reply.to_xslms(network).map_err(Error::new);
    }
    check_label(&me.label).map_err(Error::new)?;
    let key0 = seed.vault_key_at(invite.account, 0);
    if key0.pubkey == invite.key0 {
        return Err(Error::new("this wallet made that invite"));
    }
    let pool = seed.vault_pool(invite.account, u32::from(invite.pool_size), progress);
    let reply =
        Response::new(network, invite, me.role, me.label, pool, &key0, rng).map_err(Error::new)?;
    let message = reply.to_xslms(network).map_err(Error::new)?;
    state.joins.push(Join {
        invite: invite.clone(),
        reply,
    });
    Ok(message)
}

/// Read an invite and check it's for `network`.
pub fn parse_invite(text: &str, network: Network) -> Result<Invite, Error> {
    let (net, invite) = Invite::from_xslms(text.trim()).map_err(Error::new)?;
    if net != network {
        return Err(Error::new(format!(
            "that invite is for {}, not {}",
            net.name(),
            network.name()
        )));
    }
    Ok(invite)
}

/// Add a vault from a backup or `xslms1:v:` message, as [`crate::vault::add_vault`] does. A
/// vault from an invite this wallet joined must match it: same shape and account, the creator
/// in it, and this wallet's whole pool in it. Otherwise it's refused, since the wallet couldn't
/// sign for it. Returns the vault's position and whether it came from a join.
pub fn import(
    state: &mut WalletState,
    seed: &MasterSeed,
    network: Network,
    text: &str,
) -> Result<(usize, bool), Error> {
    let (vault, session) = parse_vault_session(text, network)?;
    let Some(j) = session.and_then(|s| state.joins.iter().position(|j| j.invite.session == s))
    else {
        return Ok((crate::vault::add_vault(state, vault, seed)?, false));
    };
    let join = &state.joins[j];
    let i = &join.invite;
    let has = |pool: &[[u8; electuary_xsl::types::PK_LEN]]| {
        vault.cosigners.iter().any(|c| c.pool == pool)
    };
    let creator_in = vault.cosigners.iter().any(|c| c.pool[0] == i.key0);
    if vault.account != i.account
        || vault.threshold != i.threshold
        || vault.cosigners.len() != usize::from(i.total)
        || vault.pool_size() != u32::from(i.pool_size)
        || !creator_in
        || !has(&join.reply.pool)
    {
        return Err(Error::new(
            "that vault doesn't match the invite this wallet joined: it doesn't hold this wallet's keys as sent, or its shape or creator differ. Don't use it; ask the creator to send it again",
        ));
    }
    let v = add_new_vault(state, vault, seed)?;
    state.joins.remove(j);
    Ok((v, true))
}

/// Add a vault made just now. Its addresses are new, so no earlier block can hold its coins and
/// the wallet's chain is kept.
fn add_new_vault(state: &mut WalletState, vault: Vault, seed: &MasterSeed) -> Result<usize, Error> {
    if state.vaults.iter().any(|v| v.vault.id() == vault.id()) {
        return Err(Error::new("the wallet already has that vault"));
    }
    let me = find_me(&vault, seed);
    state.vaults.push(crate::vault::WalletVault {
        vault,
        me,
        scanned: true,
        searched: 0,
        open: Vec::new(),
    });
    Ok(state.vaults.len() - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand_chacha::ChaCha20Rng;
    use rand_core::SeedableRng;

    fn wallet() -> WalletState {
        WalletState::new(Network::Devnet)
    }

    fn me(label: &str) -> Me {
        Me {
            role: CosignerRole::Phone,
            label: label.into(),
        }
    }

    #[test]
    fn three_wallets_make_a_vault() {
        let net = Network::Devnet;
        let seeds: Vec<MasterSeed> = (1..=3).map(|b| MasterSeed::from_bytes([b; 64])).collect();
        let mut states: Vec<WalletState> = (0..3).map(|_| wallet()).collect();
        let mut rng = ChaCha20Rng::from_seed([4; 32]);
        let new = NewVault {
            name: "Family".into(),
            threshold: 2,
            total: 3,
            me: me("a"),
            pool_size: 4,
        };
        let s = create(&mut states[0], &seeds[0], net, new, &|_| {}, &mut rng).unwrap();
        let invite = states[0].setups[s].invite.clone();
        assert_eq!(invite.account, 1);
        let msg = invite.to_xslms(net).unwrap();
        let invite = parse_invite(&msg, net).unwrap();
        assert!(parse_invite(&msg, Network::Testnet).is_err());
        assert!(join(
            &mut states[0],
            &seeds[0],
            net,
            &invite,
            me("a"),
            &|_| {},
            &mut rng
        )
        .is_err());

        let rb = join(
            &mut states[1],
            &seeds[1],
            net,
            &invite,
            me("b"),
            &|_| {},
            &mut rng,
        )
        .unwrap();
        let again = join(
            &mut states[1],
            &seeds[1],
            net,
            &invite,
            me("b"),
            &|_| {},
            &mut rng,
        )
        .unwrap();
        assert_eq!(rb, again);
        let rc = join(
            &mut states[2],
            &seeds[2],
            net,
            &invite,
            me("c"),
            &|_| {},
            &mut rng,
        )
        .unwrap();

        assert!(matches!(
            add_reply(&mut states[0], &seeds[0], net, &rb).unwrap(),
            Added::Waiting { .. }
        ));
        assert!(add_reply(&mut states[0], &seeds[0], net, &rb).is_err());
        let Added::Done { vault, message } =
            add_reply(&mut states[0], &seeds[0], net, &rc).unwrap()
        else {
            panic!("expected the vault");
        };
        assert!(states[0].setups.is_empty());
        let made = states[0].vaults[vault].vault.clone();
        assert!(states[0].vaults[vault].me.is_some());
        assert!(made.cosigners.iter().all(|c| c.role == CosignerRole::Phone));

        // A vault with someone's keys swapped is refused by the joiner it leaves out.
        let mut forged = made.clone();
        forged.cosigners.retain(|c| c.label != "b");
        forged.cosigners.push(electuary_xsl::vault::Cosigner {
            label: "b".into(),
            pool: seeds[0].vault_pool(9, 4, &|_| {}),
            ..made.cosigners[0].clone()
        });
        let forged = Vault::new(forged.name, 2, 1, forged.cosigners).unwrap();
        let forged = forged.to_xslms(net, invite.session);
        assert!(import(&mut states[1], &seeds[1], net, &forged).is_err());

        for (st, seed) in states[1..].iter_mut().zip(&seeds[1..]) {
            let (v, joined) = import(st, seed, net, &message).unwrap();
            assert!(joined);
            assert!(st.joins.is_empty());
            assert_eq!(st.vaults[v].vault, made);
            assert!(st.vaults[v].me.is_some());
        }
        assert_eq!(next_account(&states[0]), 2);
        assert!(account_in_use(&states[1], 1));
    }
}
