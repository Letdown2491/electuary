//! Multisig vaults: making and joining them, and paying from them together.

use std::sync::Arc;

use electuary_client::cosign::{self, Review};
use electuary_client::pairing::{self, Added, Me, NewVault};
use electuary_client::vault::backup_json;
use electuary_client::WalletState;
use electuary_xsl::address::{format_address, parse_address};
use electuary_xsl::partial::PartialTx;
use electuary_xsl::types::OutPoint;
use electuary_xsl::vault::CosignerRole;
use rand_core::OsRng;

use crate::wallet::{now, parse_txid};
use crate::{failed, Progress, ProgressListener, SendAmount, Sent, Server, Wallet, WalletError};

/// A vault in the wallet.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct VaultInfo {
    /// What the other calls know it by.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Signatures a payment needs.
    pub threshold: u32,
    /// The cosigners' names.
    pub cosigners: Vec<String>,
    /// This wallet's name among them, or null if it can only watch.
    pub me: Option<String>,
    /// A code every cosigner should see the same. Ask the user to compare it before anyone pays
    /// into the vault.
    pub security_code: String,
}

/// An invite to a vault, to show before joining.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct InviteDetails {
    /// The vault's name.
    pub name: String,
    /// Who made the invite.
    pub from: String,
    /// Signatures a payment will need.
    pub threshold: u32,
    /// Cosigners the vault will have.
    pub cosigners: u32,
    /// Addresses it will have.
    pub addresses: u32,
    /// Whether this wallet has joined already.
    pub joined: bool,
    /// Whether another of this wallet's vaults uses the same keys, so that payments from the two
    /// could be linked. Warn the user if so.
    pub shares_keys: bool,
}

/// A vault that isn't finished yet.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct VaultSetup {
    /// What the other calls know it by.
    pub id: String,
    /// The vault's name.
    pub name: String,
    /// Signatures a payment will need.
    pub threshold: u32,
    /// Cosigners it will have.
    pub cosigners: u32,
    /// Whether this wallet is the one making it.
    pub mine: bool,
    /// The cosigners who have joined, as far as this wallet knows.
    pub joined: Vec<String>,
    /// What to send: the invite for the other cosigners, or this wallet's reply to one.
    pub message: String,
}

/// What adding a cosigner's reply did.
#[derive(Debug, Clone, uniffi::Enum)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(
        tag = "kind",
        rename_all = "camelCase",
        rename_all_fields = "camelCase"
    )
)]
pub enum ReplyAdded {
    /// More replies are needed.
    Waiting { setup: VaultSetup },
    /// That was the last one. Send `message` to every cosigner, so they can add the vault too.
    Done { vault: VaultInfo, message: String },
}

/// One recipient of a payment.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct PaidTo {
    /// The address.
    pub address: String,
    /// What it gets, in grains.
    pub amount: u64,
}

/// What a vault payment does, worked out from the payment itself and this wallet's own view of
/// the chain. Show it, warnings included, before the user signs or sends.
#[derive(Debug, Clone, uniffi::Record)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(rename_all = "camelCase")
)]
pub struct VaultPayment {
    /// The transaction's id.
    pub txid: String,
    /// The vault it spends from.
    pub vault_id: String,
    /// Who gets paid.
    pub paid: Vec<PaidTo>,
    /// What goes back to the vault, in grains.
    pub change: u64,
    /// The fee in grains.
    pub fee: u64,
    /// The finished transaction's size in bytes.
    pub size: u64,
    /// The cosigners who have signed.
    pub signed_by: Vec<String>,
    /// Signatures it needs.
    pub threshold: u32,
    /// Whether it has every signature it needs, and can be sent.
    pub ready: bool,
    /// Things to know before signing.
    pub warnings: Vec<String>,
    /// The payment as text, to pass to the other cosigners.
    pub message: String,
}

pub(crate) fn position(state: &WalletState, id: &str) -> Result<usize, WalletError> {
    state
        .vaults
        .iter()
        .position(|v| hex::encode(v.vault.id()) == id)
        .ok_or_else(|| failed("the wallet has no such vault"))
}

fn parse_coin(id: &str) -> Option<OutPoint> {
    let mut parts = id.split(':');
    let at = OutPoint {
        height: parts.next()?.parse().ok()?,
        tx_index: parts.next()?.parse().ok()?,
        out_index: parts.next()?.parse().ok()?,
    };
    parts.next().is_none().then_some(at)
}

/// This device, as other cosigners see it. Vault messages have no kind for browsers, which mostly
/// run on computers.
fn this_device(label: String) -> Me {
    let role = if cfg!(target_arch = "wasm32") {
        CosignerRole::Desktop
    } else {
        CosignerRole::Phone
    };
    Me { role, label }
}

/// Report key derivation to an app's listener.
fn keys(listener: Option<Arc<dyn ProgressListener>>, total: u16) -> impl Fn(u32) + Sync {
    move |done| {
        if let Some(l) = &listener {
            l.on_progress(Progress::Keys {
                done,
                total: total.into(),
            });
        }
    }
}

impl Wallet {
    fn vault_info(&self, state: &WalletState, v: usize) -> VaultInfo {
        let wv = &state.vaults[v];
        let labels = wv.vault.cosigners.iter().map(|c| c.label.clone());
        VaultInfo {
            id: hex::encode(wv.vault.id()),
            name: wv.vault.name.clone(),
            threshold: wv.vault.threshold.into(),
            cosigners: labels.collect(),
            me: wv.me.map(|i| wv.vault.cosigners[i].label.clone()),
            security_code: wv.vault.security_code(self.network),
        }
    }

    fn setup_info(&self, setup: &pairing::Setup) -> Result<VaultSetup, WalletError> {
        let i = &setup.invite;
        Ok(VaultSetup {
            id: hex::encode(i.session),
            name: i.name.clone(),
            threshold: i.threshold.into(),
            cosigners: i.total.into(),
            mine: true,
            joined: setup.replies.iter().map(|r| r.label.clone()).collect(),
            message: i.to_xslms(self.network).map_err(failed)?,
        })
    }

    /// Read a payment, with any signatures the wallet already has for it.
    fn read_payment(&self, state: &WalletState, text: &str) -> Result<PartialTx, WalletError> {
        let mut p = cosign::parse_payment(text.trim(), self.network)?;
        if let Some(open) = cosign::open_payment(state, &p.txid()) {
            p.merge(open).map_err(failed)?;
        }
        Ok(p)
    }

    fn describe(&self, state: &WalletState, p: &PartialTx) -> Result<VaultPayment, WalletError> {
        let review: Review = cosign::review(state, p)?;
        let vault = &state.vaults[review.vault].vault;
        let signed_by = cosign::signers(state, &review)
            .into_iter()
            .map(|c| vault.cosigners[c].label.clone())
            .collect();
        let paid = review.paid.iter().map(|o| PaidTo {
            address: format_address(self.network, o.addr_version, &o.addr_hash),
            amount: o.amount,
        });
        Ok(VaultPayment {
            txid: hex::encode(p.txid()),
            vault_id: hex::encode(vault.id()),
            paid: paid.collect(),
            change: review.change,
            fee: review.fee,
            size: review.size as u64,
            signed_by,
            threshold: vault.threshold.into(),
            ready: review.progress.iter().all(|p| p.done()),
            warnings: review.warnings,
            message: p.to_xslms(self.network).map_err(failed)?,
        })
    }
}

#[cfg_attr(not(target_arch = "wasm32"), uniffi::export)]
impl Wallet {
    /// The wallet's vaults.
    pub fn vaults(&self) -> Vec<VaultInfo> {
        let state = self.read();
        (0..state.vaults.len())
            .map(|v| self.vault_info(&state, v))
            .collect()
    }

    /// Add a vault from a backup, or from the message its maker sent. Returns the vault. A vault
    /// this wallet joined is refused if it doesn't match the invite.
    ///
    /// The next sync looks for its payments. If it may be older than the wallet, that sync starts
    /// again from the first block.
    pub fn import_vault(&self, text: String) -> Result<VaultInfo, WalletError> {
        let mut state = self.work()?;
        let (v, _) = pairing::import(&mut state, &*self.seed()?, self.network, text.trim())?;
        Ok(self.vault_info(&state, v))
    }

    /// A vault's backup, as JSON. Every cosigner should keep one: the recovery phrases alone
    /// can't find the vault again.
    pub fn export_vault(&self, vault_id: String) -> Result<String, WalletError> {
        let state = self.read();
        let v = position(&state, &vault_id)?;
        Ok(backup_json(&state.vaults[v].vault, self.network, now()))
    }

    /// Start making a vault with other people or devices. Send the returned setup's message to
    /// each of them, and add each reply with [`Wallet::add_vault_reply`].
    ///
    /// `label` is this wallet's name among the cosigners, and `addresses` is how many times the
    /// vault can be paid at a fresh address, about twice over. This derives that many keys, so
    /// run it on a background dispatcher: 500 take a few seconds.
    pub fn create_vault(
        &self,
        name: String,
        threshold: u8,
        cosigners: u8,
        label: String,
        addresses: u16,
        listener: Option<Arc<dyn ProgressListener>>,
    ) -> Result<VaultSetup, WalletError> {
        let mut state = self.work()?;
        let new = NewVault {
            name,
            threshold,
            total: cosigners,
            me: this_device(label),
            pool_size: addresses,
        };
        let progress = keys(listener, addresses);
        let s = pairing::create(
            &mut state,
            &*self.seed()?,
            self.network,
            new,
            &progress,
            &mut OsRng,
        )?;
        self.setup_info(&state.setups[s])
    }

    /// Add a cosigner's reply to a vault this wallet is making.
    pub fn add_vault_reply(&self, reply: String) -> Result<ReplyAdded, WalletError> {
        let mut state = self.work()?;
        let added = pairing::add_reply(&mut state, &*self.seed()?, self.network, reply.trim())?;
        Ok(match added {
            Added::Waiting { setup, .. } => ReplyAdded::Waiting {
                setup: self.setup_info(&state.setups[setup])?,
            },
            Added::Done { vault, message } => ReplyAdded::Done {
                vault: self.vault_info(&state, vault),
                message,
            },
        })
    }

    /// Read an invite, to show before joining.
    pub fn read_vault_invite(&self, invite: String) -> Result<InviteDetails, WalletError> {
        let i = pairing::parse_invite(&invite, self.network)?;
        let state = self.read();
        let joined = state.joins.iter().any(|j| j.invite == i);
        Ok(InviteDetails {
            joined,
            shares_keys: !joined && pairing::account_in_use(&state, i.account),
            name: i.name,
            from: i.label,
            threshold: i.threshold.into(),
            cosigners: i.total.into(),
            addresses: i.pool_size.into(),
        })
    }

    /// Join a vault, and return the reply to send back. Add the finished vault its maker sends
    /// with [`Wallet::import_vault`]. This derives a key for each of the vault's addresses, so
    /// run it on a background dispatcher.
    pub fn join_vault(
        &self,
        invite: String,
        label: String,
        listener: Option<Arc<dyn ProgressListener>>,
    ) -> Result<String, WalletError> {
        let invite = pairing::parse_invite(&invite, self.network)?;
        let mut state = self.work()?;
        let progress = keys(listener, invite.pool_size);
        Ok(pairing::join(
            &mut state,
            &*self.seed()?,
            self.network,
            &invite,
            this_device(label),
            &progress,
            &mut OsRng,
        )?)
    }

    /// Vaults that aren't finished: ones this wallet is making, then ones it has joined.
    pub fn vault_setups(&self) -> Result<Vec<VaultSetup>, WalletError> {
        let state = self.read();
        let mine = state.setups.iter().map(|s| self.setup_info(s));
        let joined = state.joins.iter().map(|j| {
            Ok(VaultSetup {
                id: hex::encode(j.invite.session),
                name: j.invite.name.clone(),
                threshold: j.invite.threshold.into(),
                cosigners: j.invite.total.into(),
                mine: false,
                joined: vec![j.invite.label.clone(), j.reply.label.clone()],
                message: j.reply.to_xslms(self.network).map_err(failed)?,
            })
        });
        mine.chain(joined).collect()
    }

    /// Give up on a vault that isn't finished. Returns whether it was there.
    pub fn abandon_vault_setup(&self, setup_id: String) -> Result<bool, WalletError> {
        let mut state = self.work()?;
        let before = state.setups.len() + state.joins.len();
        let keep = |session: &[u8; 8]| hex::encode(session) != setup_id;
        state.setups.retain(|s| keep(&s.invite.session));
        state.joins.retain(|j| keep(&j.invite.session));
        Ok(state.setups.len() + state.joins.len() != before)
    }

    /// Work out a payment from a vault, unsigned. Sync first. Nothing is kept until the payment
    /// is signed or given to [`Wallet::keep_vault_payment`].
    ///
    /// `coins` picks the coins to spend by [`Coin::id`](crate::Coin::id), or leaves the choice to
    /// the wallet if it's empty.
    pub fn propose_vault_payment(
        &self,
        vault_id: String,
        address: String,
        amount: SendAmount,
        fee_rate: u64,
        coins: Vec<String>,
    ) -> Result<VaultPayment, WalletError> {
        let to = parse_address(address.trim(), self.network).map_err(failed)?;
        let only = coins
            .iter()
            .map(|c| parse_coin(c).ok_or_else(|| failed(format!("{c:?} isn't a coin"))))
            .collect::<Result<Vec<OutPoint>, _>>()?;
        let state = self.read();
        let v = position(&state, &vault_id)?;
        let proposal = cosign::propose(
            &state,
            v,
            &to,
            amount.into(),
            fee_rate,
            (!only.is_empty()).then_some(only.as_slice()),
        )?;
        self.describe(&state, &proposal.payment)
    }

    /// Check a payment a cosigner sent, and say what it does. Sync first.
    pub fn review_vault_payment(&self, payment: String) -> Result<VaultPayment, WalletError> {
        let state = self.read();
        let p = self.read_payment(&state, &payment)?;
        self.describe(&state, &p)
    }

    /// Sign a payment and keep it as open. Pass the returned one's message to the next cosigner,
    /// or send it if it's ready.
    pub fn sign_vault_payment(&self, payment: String) -> Result<VaultPayment, WalletError> {
        let mut state = self.work()?;
        let mut p = self.read_payment(&state, &payment)?;
        cosign::sign(&state, &*self.seed()?, &mut p, &mut OsRng)?;
        cosign::remember(&mut state, &p);
        self.describe(&state, &p)
    }

    /// Keep a payment as open without signing it, adding any new signatures to the ones the wallet
    /// has. Its coins stay out of new payments until it's sent or cancelled.
    pub fn keep_vault_payment(&self, payment: String) -> Result<VaultPayment, WalletError> {
        let mut state = self.work()?;
        let p = self.read_payment(&state, &payment)?;
        let described = self.describe(&state, &p)?;
        cosign::remember(&mut state, &p);
        Ok(described)
    }

    /// A vault's open payments.
    pub fn open_vault_payments(&self, vault_id: String) -> Result<Vec<VaultPayment>, WalletError> {
        let state = self.read();
        let v = position(&state, &vault_id)?;
        let open = state.vaults[v].open.iter();
        open.map(|p| self.describe(&state, p)).collect()
    }

    /// Drop an open payment, so its coins can be used again. Cosigners who already have it can
    /// still send it. Returns whether it was there.
    pub fn cancel_vault_payment(&self, txid: String) -> Result<bool, WalletError> {
        let txid = parse_txid(&txid)?;
        Ok(cosign::forget(&mut *self.work()?, &txid))
    }

    /// Send a payment that has every signature it needs. It fails the way [`Wallet::submit`]
    /// does.
    pub async fn submit_vault_payment(
        &self,
        servers: Vec<Arc<dyn Server>>,
        payment: String,
    ) -> Result<Sent, WalletError> {
        let tx = {
            let state = self.read();
            cosign::finish(&state, &self.read_payment(&state, &payment)?)?
        };
        let sent = self.send(servers, &tx).await?;
        // The next sync would drop it too, now that its coins are spent.
        if let Ok(mut state) = self.work() {
            cosign::forget(&mut state, &tx.txid());
        }
        Ok(sent)
    }
}
