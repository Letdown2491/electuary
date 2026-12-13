//! Multisig vaults in the wallet: importing them from Scruple's formats and keeping them in
//! the wallet's state.

use electuary_xsl::keys::MasterSeed;
use electuary_xsl::params::Network;
use electuary_xsl::partial::PartialTx;
use electuary_xsl::types::PK_LEN;
use electuary_xsl::vault::{base64url_decode, base64url_encode, Cosigner, CosignerRole, Vault};
use electuary_xsl::Hash32;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::state::WalletState;
use crate::Error;

const BACKUP_FORMAT: &str = "scruple-vault-config-v1";

/// A vault the wallet watches, and may cosign for.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WalletVault {
    /// The vault, stored as an `xslms1:v:` message.
    #[serde(with = "as_message")]
    pub vault: Vault,
    /// Which cosigner this wallet's seed is, if any. Without one it can only watch.
    pub me: Option<usize>,
    /// Whether a sync has finished looking for its transactions.
    #[serde(default)]
    pub scanned: bool,
    /// While one hasn't, how many of its addresses have been looked for in the blocks the wallet
    /// has searched.
    #[serde(default)]
    pub searched: u32,
    /// Payments this wallet proposed or signed that haven't been submitted. Their coins are
    /// kept out of new proposals until they're spent or the payment is cancelled.
    #[serde(default, with = "as_payments")]
    pub open: Vec<PartialTx>,
}

mod as_payments {
    use super::*;

    pub fn serialize<S: Serializer>(v: &[PartialTx], s: S) -> Result<S::Ok, S::Error> {
        // As for the vault, the network byte doesn't matter here.
        let msgs: Result<Vec<String>, String> =
            v.iter().map(|p| p.to_xslms(Network::Mainnet)).collect();
        msgs.map_err(serde::ser::Error::custom)?.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<PartialTx>, D::Error> {
        Vec::<String>::deserialize(d)?
            .iter()
            .map(|m| PartialTx::from_xslms(m).map(|(_, p)| p))
            .collect::<Result<_, _>>()
            .map_err(serde::de::Error::custom)
    }
}

mod as_message {
    use super::*;

    pub fn serialize<S: Serializer>(v: &Vault, s: S) -> Result<S::Ok, S::Error> {
        // The network byte and session id don't matter here; the wallet has its own network.
        v.to_xslms(Network::Mainnet, [0; 8]).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vault, D::Error> {
        let s = String::deserialize(d)?;
        Vault::from_xslms(&s)
            .map(|(_, v)| v)
            .map_err(serde::de::Error::custom)
    }
}

/// Read a vault from a `.scruple-vault.json` backup or an `xslms1:v:` message, as Scruple's
/// wallet exports them, and check it's for `network`.
pub fn parse_vault(text: &str, network: Network) -> Result<Vault, Error> {
    parse_vault_session(text, network).map(|(vault, _)| vault)
}

/// As [`parse_vault`], also returning the session id of the setup that made the vault, which
/// only an `xslms1:v:` message carries. Every key is checked to be a genuine SQIsign key, as
/// Scruple's wallet checks them.
pub fn parse_vault_session(
    text: &str,
    network: Network,
) -> Result<(Vault, Option<[u8; 8]>), Error> {
    let text = text.trim();
    let (net, session, vault) = if text
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("xslms1:"))
    {
        let (net, session, vault) = Vault::from_xslms_session(text).map_err(Error::new)?;
        (net, Some(session), vault)
    } else {
        let (net, vault) = parse_backup(text)?;
        (net, None, vault)
    };
    if net != network {
        return Err(Error::new(format!(
            "that vault is for {}, not {}",
            net.name(),
            network.name()
        )));
    }
    vault.check_keys().map_err(Error::new)?;
    Ok((vault, session))
}

#[derive(Serialize, Deserialize)]
struct BackupFile {
    format: String,
    network: String,
    vault: BackupVault,
    security_code: String,
    checksum_hex: String,
}

#[derive(Serialize, Deserialize)]
struct BackupVault {
    id: String,
    name: String,
    threshold: u8,
    cosigners: Vec<BackupCosigner>,
    created_at: u64,
    #[serde(default)]
    account: u32,
    #[serde(default)]
    next_receive_index: u32,
    #[serde(default = "one")]
    next_change_index: u32,
}

fn one() -> u32 {
    1
}

#[derive(Serialize, Deserialize)]
struct BackupCosigner {
    label: String,
    role: String,
    pubkey_hex: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pubkey_pool_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup_reserve_b64: Option<String>,
}

fn unpack(b64: &str) -> Result<Vec<[u8; PK_LEN]>, Error> {
    let raw = base64url_decode(b64.trim()).map_err(Error::new)?;
    if raw.len() % PK_LEN != 0 {
        return Err(Error::new("a key pool in the vault backup is damaged"));
    }
    Ok(raw
        .chunks(PK_LEN)
        .map(|c| c.try_into().expect("PK_LEN bytes"))
        .collect())
}

fn pack(keys: &[[u8; PK_LEN]]) -> String {
    base64url_encode(&keys.concat())
}

fn parse_backup(json: &str) -> Result<(Network, Vault), Error> {
    let file: BackupFile = serde_json::from_str(json)
        .map_err(|e| Error::new(format!("not a vault backup or xslms1: message: {e}")))?;
    if file.format != BACKUP_FORMAT {
        return Err(Error::new(format!(
            "unsupported vault backup format {:?}",
            file.format
        )));
    }
    let network = Network::from_name(file.network.trim().to_ascii_lowercase().as_str())
        .ok_or_else(|| Error::new(format!("unknown network {:?}", file.network)))?;
    let mut cosigners = Vec::new();
    for c in file.vault.cosigners {
        let key0: [u8; PK_LEN] = hex::decode(c.pubkey_hex.trim())
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| Error::new("a cosigner key in the vault backup is damaged"))?;
        let pool = match c.pubkey_pool_b64.as_deref().map(str::trim) {
            None | Some("") => vec![key0],
            Some(b64) => unpack(b64)?,
        };
        if pool.first() != Some(&key0) {
            return Err(Error::new(
                "a cosigner's key pool doesn't start with their key",
            ));
        }
        let reserve = match c.backup_reserve_b64.as_deref().map(str::trim) {
            None | Some("") => Vec::new(),
            Some(b64) => unpack(b64)?,
        };
        cosigners.push(Cosigner {
            role: CosignerRole::from_name(&c.role).map_err(Error::new)?,
            label: c.label,
            pool,
            reserve,
        });
    }
    let vault = Vault::new(
        file.vault.name,
        file.vault.threshold,
        file.vault.account,
        cosigners,
    )
    .map_err(Error::new)?;
    if !file.vault.id.eq_ignore_ascii_case(&hex::encode(vault.id())) {
        return Err(Error::new("the vault backup's id doesn't match its keys"));
    }
    if file.security_code.trim() != vault.security_code(network) {
        return Err(Error::new(
            "the vault backup's security code doesn't match its keys",
        ));
    }
    if !file
        .checksum_hex
        .trim()
        .eq_ignore_ascii_case(&hex::encode(vault.backup_checksum(network)))
    {
        return Err(Error::new(
            "the vault backup's checksum doesn't match; the file is damaged or was changed",
        ));
    }
    Ok((network, vault))
}

/// Write `vault` as a `.scruple-vault.json` backup, as Scruple's wallet does.
pub fn backup_json(vault: &Vault, network: Network, created_at: u64) -> String {
    let file = BackupFile {
        format: BACKUP_FORMAT.into(),
        network: network.name().into(),
        vault: BackupVault {
            id: hex::encode(vault.id()),
            name: vault.name.clone(),
            threshold: vault.threshold,
            cosigners: vault
                .cosigners
                .iter()
                .map(|c| BackupCosigner {
                    label: c.label.clone(),
                    role: c.role.name().into(),
                    pubkey_hex: hex::encode(c.pool[0]),
                    pubkey_pool_b64: (c.pool.len() > 1).then(|| pack(&c.pool)),
                    backup_reserve_b64: (!c.reserve.is_empty()).then(|| pack(&c.reserve)),
                })
                .collect(),
            created_at,
            account: vault.account,
            next_receive_index: 0,
            next_change_index: 1,
        },
        security_code: vault.security_code(network),
        checksum_hex: hex::encode(vault.backup_checksum(network)),
    };
    serde_json::to_string_pretty(&file).expect("serializable")
}

/// Which of `vault`'s cosigners `seed` is, if any. Derives one key.
pub fn find_me(vault: &Vault, seed: &MasterSeed) -> Option<usize> {
    let mine = seed.vault_key_at(vault.account, 0).pubkey;
    vault.cosigners.iter().position(|c| c.pool[0] == mine)
}

/// The address hashes of `vault` from index 0 up to `count`, capped at its pool.
pub fn vault_addresses(vault: &Vault, count: u32) -> Vec<Hash32> {
    (0..count.min(vault.pool_size()))
        .map(|i| vault.addr_hash_at(i))
        .collect()
}

/// Add `vault` to the wallet, working out whether `seed` is one of its cosigners. Returns its
/// position in [`WalletState::vaults`].
///
/// A vault can be older than the wallet's birthday, so a wallet that started at a checkpoint
/// drops its chain and the next sync starts again from the first block.
pub fn add_vault(state: &mut WalletState, vault: Vault, seed: &MasterSeed) -> Result<usize, Error> {
    if state.vaults.iter().any(|v| v.vault.id() == vault.id()) {
        return Err(Error::new("the wallet already has that vault"));
    }
    if state.base() > 0 {
        state.anchor = None;
        state.birthday = None;
        state.block_hashes.clear();
        state.filters.clear();
        state.searched = None;
        state.downloads.clear();
    }
    let me = find_me(&vault, seed);
    state.vaults.push(WalletVault {
        vault,
        me,
        scanned: false,
        searched: 0,
        open: Vec::new(),
    });
    Ok(state.vaults.len() - 1)
}
