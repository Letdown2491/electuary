//! [`Wallet`], [`Payment`] and [`FeeBump`]: the shared wallet, for JavaScript.

use std::future::Future;
use std::sync::Arc;

use electuary_mobile as m;
use futures_util::future::{select, Either};
use js_sys::{Function, Promise};
use serde::Serialize;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::{future_to_promise, JsFuture};

use crate::{account, amount, error, int, js, network, number, to_js};

/// Run `work`, giving up on it if `signal` (an `AbortSignal`) is aborted first.
pub(crate) async fn abortable(
    signal: Option<JsValue>,
    work: impl Future<Output = Result<JsValue>> + 'static,
) -> Result<JsValue> {
    let Some(signal) = signal.filter(|s| !s.is_undefined() && !s.is_null()) else {
        return work.await;
    };
    let aborted = JsFuture::from(crate::http::when_aborted(&signal));
    match select(Box::pin(work), aborted).await {
        Either::Left((done, _)) => done,
        // Dropping the work hangs up its requests.
        Either::Right((reason, _)) => Err(reason.err().unwrap_or(JsValue::UNDEFINED)),
    }
}

/// Run `work` and settle a promise with what it gives.
fn promise<T: Serialize>(
    work: impl Future<Output = std::result::Result<T, m::WalletError>> + 'static,
) -> Promise {
    future_to_promise(async move { work.await.map(|v| to_js(&v)).map_err(error) })
}

/// An open wallet. Keep one per wallet for the whole app, and run it in a worker or an
/// extension's background script: making keys and vaults takes seconds, and would freeze a page.
#[wasm_bindgen]
pub struct Wallet {
    inner: Arc<m::Wallet>,
}

/// A signed payment that hasn't been sent. Nothing happens until `Wallet.submit`.
#[wasm_bindgen]
pub struct Payment {
    inner: Arc<m::Payment>,
}

#[wasm_bindgen]
impl Payment {
    /// What it does.
    #[wasm_bindgen(unchecked_return_type = "PaymentDetails")]
    pub fn details(&self) -> JsValue {
        to_js(&self.inner.details())
    }
}

/// A signed fee increase that hasn't been sent. Nothing happens until `Wallet.submitBump`.
#[wasm_bindgen]
pub struct FeeBump {
    inner: Arc<m::FeeBump>,
}

#[wasm_bindgen]
impl FeeBump {
    /// What it does.
    #[wasm_bindgen(unchecked_return_type = "FeeBumpDetails")]
    pub fn details(&self) -> JsValue {
        to_js(&self.inner.details())
    }
}

type Result<T> = std::result::Result<T, JsValue>;

#[wasm_bindgen]
impl Wallet {
    /// Make a wallet from a new or restored recovery phrase, given as UTF-8 bytes. Fill the array
    /// with zeros once the wallet is made. Give a restored wallet its birthday if the user has it,
    /// and a new one `newWalletBirthday(network)`; without one, a restore starts from the first
    /// block.
    pub fn create(
        phrase: Vec<u8>,
        #[wasm_bindgen(unchecked_param_type = "Network")] network_name: JsValue,
        birthday: Option<f64>,
    ) -> Result<Wallet> {
        let birthday = birthday.map(|b| int(b, "birthday")).transpose()?;
        let inner = m::Wallet::create(phrase, network(network_name)?, birthday).map_err(error)?;
        Ok(Self { inner })
    }

    /// Open a saved wallet with its recovery phrase.
    pub fn open(phrase: Vec<u8>, saved: Vec<u8>) -> Result<Wallet> {
        let inner = m::Wallet::open(phrase, saved).map_err(error)?;
        Ok(Self { inner })
    }

    /// Open a saved wallet without its recovery phrase. It can sync and show everything, but not
    /// pay, until `unlock`.
    #[wasm_bindgen(js_name = openLocked)]
    pub fn open_locked(saved: Vec<u8>) -> Result<Wallet> {
        let inner = m::Wallet::open_locked(saved).map_err(error)?;
        Ok(Self { inner })
    }

    /// Give a locked wallet its recovery phrase. Throws `wrongPhrase` if it's another wallet's.
    pub fn unlock(&self, phrase: Vec<u8>) -> Result<()> {
        self.inner.unlock(phrase).map_err(error)
    }

    /// Drop the keys from memory, so the wallet can sync but not pay. A call that's already using
    /// them keeps them until it ends.
    pub fn lock(&self) {
        self.inner.lock();
    }

    #[wasm_bindgen(js_name = isLocked)]
    pub fn is_locked(&self) -> bool {
        self.inner.is_locked()
    }

    /// Everything the wallet knows except its recovery phrase, to store. Save after every change
    /// and every sync, and every 15 seconds or so during a long one.
    pub fn save(&self) -> Vec<u8> {
        self.inner.save()
    }

    /// The newest block the wallet holds, or null before its first sync.
    #[wasm_bindgen(js_name = tipHeight)]
    pub fn tip_height(&self) -> Option<f64> {
        self.inner.tip_height().map(number)
    }

    /// Catch up with the chain. Give it every server the user has chosen, since comparing them is
    /// what catches one that lies.
    ///
    /// `options.onProgress` is called with each `Progress`. Aborting `options.signal` stops the
    /// sync and rejects with the signal's reason. Stopping loses nothing: the next sync carries on
    /// from there.
    ///
    /// It works while the wallet is locked, but only looks for the addresses it already has. See
    /// `SyncReport.needsUnlock`.
    #[wasm_bindgen(unchecked_return_type = "Promise<SyncReport>")]
    pub fn sync(
        &self,
        #[wasm_bindgen(unchecked_param_type = "Server[]")] servers: JsValue,
        #[wasm_bindgen(unchecked_param_type = "SyncOptions")] options: Option<JsValue>,
    ) -> Result<Promise> {
        let (wallet, servers) = (self.inner.clone(), js::servers(&servers)?);
        let options = options.filter(|o| !o.is_undefined() && !o.is_null());
        let field = |name: &str| {
            options
                .as_ref()
                .and_then(|o| js_sys::Reflect::get(o, &name.into()).ok())
                .filter(|v| !v.is_undefined() && !v.is_null())
        };
        let listener = match field("onProgress") {
            Some(f) => Some(
                f.dyn_into::<Function>()
                    .map_err(|_| js_sys::TypeError::new("onProgress must be a function"))?,
            ),
            None => None,
        };
        let signal = field("signal");
        let listener = js::listener(listener);
        Ok(future_to_promise(abortable(signal, async move {
            let report = wallet.sync(servers, listener).await.map_err(error)?;
            Ok(to_js(&report))
        })))
    }

    /// Check a server before the user adds it: that it answers, that it's on the wallet's network,
    /// and whether it agrees with what the wallet already holds. It works during a sync.
    #[wasm_bindgen(js_name = checkServer, unchecked_return_type = "Promise<ServerCheck>")]
    pub fn check_server(
        &self,
        #[wasm_bindgen(unchecked_param_type = "Server")] server: JsValue,
    ) -> Result<Promise> {
        let (wallet, server) = (self.inner.clone(), js::server(server)?);
        Ok(promise(async move { wallet.check_server(server).await }))
    }

    /// Forget every block and confirmed payment, so that the next sync checks the whole chain
    /// again. The balance is wrong until it has. Addresses, vaults and pending payments stay.
    pub fn rescan(&self) -> Result<()> {
        self.inner.rescan().map_err(error)
    }

    /// Handle a binary message from a server's `/v1/stream` WebSocket.
    #[wasm_bindgen(js_name = onStreamMessage, unchecked_return_type = "StreamAction")]
    pub fn on_stream_message(&self, message: Vec<u8>) -> Result<JsValue> {
        self.inner
            .on_stream_message(message)
            .map(|a| to_js(&a))
            .map_err(error)
    }

    /// An account's balance: the wallet's own when left out.
    #[wasm_bindgen(unchecked_return_type = "Balance")]
    pub fn balance(
        &self,
        #[wasm_bindgen(unchecked_param_type = "Account")] which: Option<JsValue>,
    ) -> Result<JsValue> {
        self.inner
            .balance(account(which)?)
            .map(|b| to_js(&b))
            .map_err(error)
    }

    /// An account's transactions, oldest first.
    #[wasm_bindgen(unchecked_return_type = "HistoryEntry[]")]
    pub fn history(
        &self,
        #[wasm_bindgen(unchecked_param_type = "Account")] which: Option<JsValue>,
    ) -> Result<JsValue> {
        self.inner
            .history(account(which)?)
            .map(|h| to_js(&h))
            .map_err(error)
    }

    /// An account's confirmed, unspent coins.
    #[wasm_bindgen(unchecked_return_type = "Coin[]")]
    pub fn coins(
        &self,
        #[wasm_bindgen(unchecked_param_type = "Account")] which: Option<JsValue>,
    ) -> Result<JsValue> {
        self.inner
            .coins(account(which)?)
            .map(|c| to_js(&c))
            .map_err(error)
    }

    /// The next address to be paid at. It stays the same until something pays it.
    #[wasm_bindgen(js_name = receiveAddress)]
    pub fn receive_address(
        &self,
        #[wasm_bindgen(unchecked_param_type = "Account")] which: Option<JsValue>,
    ) -> Result<String> {
        self.inner.receive_address(account(which)?).map_err(error)
    }

    /// Build and sign a payment from the wallet's own coins, without sending it. Sync first.
    /// `feeRate` is in grains a byte.
    #[wasm_bindgen(js_name = preparePayment)]
    pub fn prepare_payment(
        &self,
        address: String,
        #[wasm_bindgen(unchecked_param_type = "SendAmount")] how_much: JsValue,
        #[wasm_bindgen(js_name = feeRate)] fee_rate: f64,
    ) -> Result<Payment> {
        let inner = self
            .inner
            .prepare_payment(address, amount(how_much)?, int(fee_rate, "feeRate")?)
            .map_err(error)?;
        Ok(Payment { inner })
    }

    /// Send a payment. If this throws `unsure`, the payment may have gone out: never make a new
    /// one in its place. Sync to find out, or call `resubmit`.
    #[wasm_bindgen(unchecked_return_type = "Promise<Sent>")]
    pub fn submit(
        &self,
        #[wasm_bindgen(unchecked_param_type = "Server[]")] servers: JsValue,
        payment: &Payment,
    ) -> Result<Promise> {
        let (wallet, servers) = (self.inner.clone(), js::servers(&servers)?);
        let payment = payment.inner.clone();
        Ok(promise(
            async move { wallet.submit(servers, payment).await },
        ))
    }

    /// Send a pending payment again. It can't pay twice.
    #[wasm_bindgen(unchecked_return_type = "Promise<Sent>")]
    pub fn resubmit(
        &self,
        #[wasm_bindgen(unchecked_param_type = "Server[]")] servers: JsValue,
        txid: String,
    ) -> Result<Promise> {
        let (wallet, servers) = (self.inner.clone(), js::servers(&servers)?);
        Ok(promise(async move { wallet.resubmit(servers, txid).await }))
    }

    /// Transactions this wallet sent that haven't confirmed.
    pub fn pending(&self) -> Vec<String> {
        self.inner.pending()
    }

    /// Stop keeping a pending transaction, so its coins can be spent again. This doesn't take it
    /// back: if it reached the network, it can still confirm. Returns whether it was there.
    #[wasm_bindgen(js_name = forgetPending)]
    pub fn forget_pending(&self, txid: String) -> Result<bool> {
        self.inner.forget_pending(txid).map_err(error)
    }

    /// Build and sign a higher fee for a pending payment, to show before sending.
    #[wasm_bindgen(js_name = prepareBump)]
    pub fn prepare_bump(
        &self,
        txid: String,
        #[wasm_bindgen(js_name = feeRate)] fee_rate: f64,
    ) -> Result<FeeBump> {
        let inner = self
            .inner
            .prepare_bump(txid, int(fee_rate, "feeRate")?)
            .map_err(error)?;
        Ok(FeeBump { inner })
    }

    /// Send a fee increase through every server. Unless one accepts it, the wallet goes on treating
    /// the old payment as the pending one. On `unsure` either of them may confirm, but never both.
    #[wasm_bindgen(js_name = submitBump, unchecked_return_type = "Promise<Sent>")]
    pub fn submit_bump(
        &self,
        #[wasm_bindgen(unchecked_param_type = "Server[]")] servers: JsValue,
        bump: &FeeBump,
    ) -> Result<Promise> {
        let (wallet, servers) = (self.inner.clone(), js::servers(&servers)?);
        let bump = bump.inner.clone();
        Ok(promise(
            async move { wallet.submit_bump(servers, bump).await },
        ))
    }

    // Vaults.

    /// The wallet's vaults.
    #[wasm_bindgen(unchecked_return_type = "VaultInfo[]")]
    pub fn vaults(&self) -> JsValue {
        to_js(&self.inner.vaults())
    }

    /// Add a vault from a backup, or from the message its maker sent. A vault this wallet joined
    /// is refused if it doesn't match the invite.
    #[wasm_bindgen(js_name = importVault, unchecked_return_type = "VaultInfo")]
    pub fn import_vault(&self, text: String) -> Result<JsValue> {
        self.inner
            .import_vault(text)
            .map(|v| to_js(&v))
            .map_err(error)
    }

    /// A vault's backup, as JSON. Every cosigner should keep one: the recovery phrases alone
    /// can't find the vault again.
    #[wasm_bindgen(js_name = exportVault)]
    pub fn export_vault(
        &self,
        #[wasm_bindgen(js_name = vaultId)] vault_id: String,
    ) -> Result<String> {
        self.inner.export_vault(vault_id).map_err(error)
    }

    /// Start making a vault with other people or devices. Send the returned setup's message to
    /// each of them, and add each reply with `addVaultReply`.
    ///
    /// `label` is this wallet's name among the cosigners, and `addresses` is how many times the
    /// vault can be paid at a fresh address, about twice over. This makes that many keys, which
    /// takes about a minute for 500 in a browser.
    #[wasm_bindgen(js_name = createVault, unchecked_return_type = "VaultSetup")]
    #[allow(clippy::too_many_arguments)]
    pub fn create_vault(
        &self,
        name: String,
        threshold: u8,
        cosigners: u8,
        label: String,
        addresses: u16,
        #[wasm_bindgen(js_name = onProgress, unchecked_param_type = "(progress: Progress) => void")]
        on_progress: Option<Function>,
    ) -> Result<JsValue> {
        let listener = js::listener(on_progress);
        self.inner
            .create_vault(name, threshold, cosigners, label, addresses, listener)
            .map(|s| to_js(&s))
            .map_err(error)
    }

    /// Add a cosigner's reply to a vault this wallet is making.
    #[wasm_bindgen(js_name = addVaultReply, unchecked_return_type = "ReplyAdded")]
    pub fn add_vault_reply(&self, reply: String) -> Result<JsValue> {
        self.inner
            .add_vault_reply(reply)
            .map(|r| to_js(&r))
            .map_err(error)
    }

    /// What an invite is for, to show before joining.
    #[wasm_bindgen(js_name = readVaultInvite, unchecked_return_type = "InviteDetails")]
    pub fn read_vault_invite(&self, invite: String) -> Result<JsValue> {
        self.inner
            .read_vault_invite(invite)
            .map(|d| to_js(&d))
            .map_err(error)
    }

    /// Join a vault, and return the reply to send back. Add the finished vault its maker sends
    /// with `importVault`. This makes a key for each of the vault's addresses.
    #[wasm_bindgen(js_name = joinVault)]
    pub fn join_vault(
        &self,
        invite: String,
        label: String,
        #[wasm_bindgen(js_name = onProgress, unchecked_param_type = "(progress: Progress) => void")]
        on_progress: Option<Function>,
    ) -> Result<String> {
        let listener = js::listener(on_progress);
        self.inner
            .join_vault(invite, label, listener)
            .map_err(error)
    }

    /// Vaults that aren't finished: ones this wallet is making, then ones it has joined.
    #[wasm_bindgen(js_name = vaultSetups, unchecked_return_type = "VaultSetup[]")]
    pub fn vault_setups(&self) -> Result<JsValue> {
        self.inner.vault_setups().map(|s| to_js(&s)).map_err(error)
    }

    /// Give up on a vault that isn't finished. Returns whether it was there.
    #[wasm_bindgen(js_name = abandonVaultSetup)]
    pub fn abandon_vault_setup(
        &self,
        #[wasm_bindgen(js_name = setupId)] setup_id: String,
    ) -> Result<bool> {
        self.inner.abandon_vault_setup(setup_id).map_err(error)
    }

    /// Work out a payment from a vault, unsigned. Sync first. Nothing is kept until the payment
    /// is signed or given to `keepVaultPayment`. `coins` picks the coins to spend by `Coin.id`, or
    /// leaves the choice to the wallet if it's empty.
    #[wasm_bindgen(js_name = proposeVaultPayment, unchecked_return_type = "VaultPayment")]
    pub fn propose_vault_payment(
        &self,
        #[wasm_bindgen(js_name = vaultId)] vault_id: String,
        address: String,
        #[wasm_bindgen(unchecked_param_type = "SendAmount")] how_much: JsValue,
        #[wasm_bindgen(js_name = feeRate)] fee_rate: f64,
        coins: Vec<String>,
    ) -> Result<JsValue> {
        self.inner
            .propose_vault_payment(
                vault_id,
                address,
                amount(how_much)?,
                int(fee_rate, "feeRate")?,
                coins,
            )
            .map(|p| to_js(&p))
            .map_err(error)
    }

    /// Check a payment a cosigner sent, and say what it does. Sync first.
    #[wasm_bindgen(js_name = reviewVaultPayment, unchecked_return_type = "VaultPayment")]
    pub fn review_vault_payment(&self, payment: String) -> Result<JsValue> {
        self.inner
            .review_vault_payment(payment)
            .map(|p| to_js(&p))
            .map_err(error)
    }

    /// Sign a payment and keep it as open. Pass the returned one's message to the next cosigner,
    /// or send it if it's ready.
    #[wasm_bindgen(js_name = signVaultPayment, unchecked_return_type = "VaultPayment")]
    pub fn sign_vault_payment(&self, payment: String) -> Result<JsValue> {
        self.inner
            .sign_vault_payment(payment)
            .map(|p| to_js(&p))
            .map_err(error)
    }

    /// Keep a payment as open without signing it, adding any new signatures to the ones the wallet
    /// has. Its coins stay out of new payments until it's sent or cancelled.
    #[wasm_bindgen(js_name = keepVaultPayment, unchecked_return_type = "VaultPayment")]
    pub fn keep_vault_payment(&self, payment: String) -> Result<JsValue> {
        self.inner
            .keep_vault_payment(payment)
            .map(|p| to_js(&p))
            .map_err(error)
    }

    /// A vault's open payments.
    #[wasm_bindgen(js_name = openVaultPayments, unchecked_return_type = "VaultPayment[]")]
    pub fn open_vault_payments(
        &self,
        #[wasm_bindgen(js_name = vaultId)] vault_id: String,
    ) -> Result<JsValue> {
        self.inner
            .open_vault_payments(vault_id)
            .map(|p| to_js(&p))
            .map_err(error)
    }

    /// Drop an open payment, so its coins can be used again. Cosigners who already have it can
    /// still send it. Returns whether it was there.
    #[wasm_bindgen(js_name = cancelVaultPayment)]
    pub fn cancel_vault_payment(&self, txid: String) -> Result<bool> {
        self.inner.cancel_vault_payment(txid).map_err(error)
    }

    /// Send a payment that has every signature it needs. It fails the way `submit` does.
    #[wasm_bindgen(js_name = submitVaultPayment, unchecked_return_type = "Promise<Sent>")]
    pub fn submit_vault_payment(
        &self,
        #[wasm_bindgen(unchecked_param_type = "Server[]")] servers: JsValue,
        payment: String,
    ) -> Result<Promise> {
        let (wallet, servers) = (self.inner.clone(), js::servers(&servers)?);
        Ok(promise(async move {
            wallet.submit_vault_payment(servers, payment).await
        }))
    }
}

#[cfg(test)]
mod tests {
    // `number` and `int` carry heights and amounts across; JavaScript numbers are exact to 2^53.
    use crate::{int, number};

    #[test]
    fn numbers_cross_exactly() {
        assert_eq!(number(3_000), 3_000.0);
        assert_eq!(
            int(2_100_000_000_000_000.0, "x").ok(),
            Some(2_100_000_000_000_000)
        );
    }
}
