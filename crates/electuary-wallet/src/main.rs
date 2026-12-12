//! `electuary-wallet`: the reference command-line Scruple wallet, which syncs through Electuary
//! servers.

mod http;
mod store;

/// `println!`, but stop quietly when standard output is closed, as when piped into `head`.
macro_rules! out {
    () => { out!("") };
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        if writeln!(std::io::stdout(), $($arg)*).is_err() {
            std::process::exit(0);
        }
    }};
}

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use electuary_client::checkpoints::{new_wallet_birthday, release_checkpoints};
use electuary_client::cosign::{self, Review};
use electuary_client::pairing;
use electuary_client::state::Spent;
use electuary_client::state::{PendingTx, WalletState};
use electuary_client::vault::backup_json;
use electuary_client::{
    alert_concerns, build_bump, build_payment, match_batch, server, sync, Amount, BatchMatch,
    Error, Progress, Server, SyncOptions,
};
use electuary_client::{Account, HistoryEntry};
use electuary_protocol::StreamMessage;
use electuary_xsl::address::{format_address, parse_address};
use electuary_xsl::keys::{phrase_from_entropy, MasterSeed};
use electuary_xsl::params::{Network, GRAINS_PER_XSL};
use electuary_xsl::partial::PartialTx;
use electuary_xsl::types::{OutPoint, Transaction};
use rand_core::{OsRng, RngCore};
use zeroize::{Zeroize, Zeroizing};

use crate::http::HttpServer;
use crate::store::Contents;

/// The reference Electuary wallet for Scruple. It never tells servers which addresses it owns.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Network: mainnet, testnet or devnet.
    #[arg(long, global = true, default_value = "mainnet")]
    network: String,
    /// Wallet file (default: <data dir>/electuary/<network>.wallet).
    #[arg(long, global = true)]
    wallet: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Make a new wallet with a fresh 24-word recovery phrase.
    Create {
        /// Electuary server URL. Give it twice, for servers run by different people, so the wallet
        /// can double-check their answers.
        #[arg(long = "server", required = true)]
        servers: Vec<String>,
    },
    /// Restore a wallet from its recovery phrase (the same 24 words as the Scruple wallet).
    Restore {
        /// Electuary server URL. Give it twice, for servers run by different people, so the wallet
        /// can double-check their answers.
        #[arg(long = "server", required = true)]
        servers: Vec<String>,
        /// The wallet's birthday, if you noted it: the first block that can hold its coins.
        /// Restoring starts near it rather than at the first block. Without it, nothing is
        /// missed, but the restore takes longer.
        #[arg(long)]
        birthday: Option<u64>,
    },
    /// Download new blocks' filters and find the wallet's transactions.
    Sync,
    /// Show the balance.
    Balance {
        /// Don't sync first.
        #[arg(long)]
        offline: bool,
    },
    /// List the wallet's transactions.
    History {
        /// Don't sync first.
        #[arg(long)]
        offline: bool,
    },
    /// Show an unused address to receive to.
    Receive {
        /// Don't sync first.
        #[arg(long)]
        offline: bool,
        /// Show the address at this HD index instead (even indices receive, odd are change).
        #[arg(long)]
        index: Option<u32>,
    },
    /// List every derived address with its HD index and address hash.
    Addresses,
    /// Send XSL.
    Send {
        /// Recipient address.
        address: String,
        /// Amount in XSL (for example 1.5), or "all" to empty the wallet.
        amount: String,
        /// Fee rate in grains per byte.
        #[arg(long, default_value_t = 1)]
        fee_rate: u64,
        /// Don't ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// Show or replace the server list.
    Servers {
        /// Replace the list with these URLs.
        #[arg(long = "set")]
        set: Vec<String>,
    },
    /// Raise the fee of a sent transaction that's stuck, so it confirms sooner. Payments to
    /// others stay exactly as they were; the extra comes from your change or your other coins.
    Bump {
        /// The pending transaction's txid, as `send` or `history` shows it.
        txid: String,
        /// New fee rate in grains per byte. By default, the smallest raise nodes accept.
        #[arg(long, default_value_t = 1)]
        fee_rate: u64,
        /// Don't ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// Forget sent transactions that haven't confirmed, so their coins can be spent again.
    ForgetPending,
    /// Stay connected and report payments as they arrive, confirmed or not. Stop with Ctrl-C.
    Watch,
    /// Multisig vaults made in Scruple's wallet and shared with other cosigners.
    Vault {
        #[command(subcommand)]
        command: VaultCommand,
    },
}

#[derive(Subcommand)]
enum VaultCommand {
    /// Start making a vault with other cosigners. Prints an invite to pass to each of them;
    /// they join with `vault join` or Scruple's phone app, and you add their replies with
    /// `vault add`.
    Create {
        /// The vault's name.
        #[arg(long)]
        name: String,
        /// Signatures a payment needs.
        #[arg(long)]
        threshold: u8,
        /// Cosigners, you included.
        #[arg(long)]
        cosigners: u8,
        /// Your name, as the other cosigners will see it.
        #[arg(long, default_value = "Electuary")]
        label: String,
        /// Addresses in the vault. Every cosigner derives this many keys.
        #[arg(long, default_value_t = 500)]
        pool: u16,
    },
    /// Add a cosigner's reply to a vault you're making. With the last one in, the vault is
    /// finished and saved for you to send to every cosigner.
    Add {
        /// The reply: an xslms1:r: message, a file holding one, or - to read standard input.
        reply: String,
        /// Where to save the finished vault, or - for standard output.
        #[arg(long, default_value = "vault.txt")]
        out: PathBuf,
    },
    /// Join a vault another cosigner is making, from their invite. Saves your reply for you to
    /// send back; then add the finished vault they send with `vault import`.
    Join {
        /// The invite: an xslms1:i: message, a file holding one, or - to read standard input.
        invite: String,
        /// Your name, as the other cosigners will see it.
        #[arg(long, default_value = "Electuary")]
        label: String,
        /// Where to save your reply, or - for standard output.
        #[arg(long, default_value = "vault-reply.txt")]
        out: PathBuf,
        /// Don't ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// List the vaults you're making and the invites you've joined, and show each invite again.
    Setups,
    /// Give up making a vault, or forget an invite you joined.
    Abandon {
        /// Its number in `vault setups`.
        number: usize,
    },
    /// Add a vault from a `.scruple-vault.json` backup or a file holding an `xslms1:v:`
    /// message, as Scruple's wallet exports them. Use - to read it from standard input.
    Import {
        /// The file.
        file: PathBuf,
    },
    /// List the wallet's vaults with their balances.
    List {
        /// Don't sync first.
        #[arg(long)]
        offline: bool,
    },
    /// Show an unused vault address to receive to.
    Receive {
        /// The vault's name or its number in `vault list`.
        vault: String,
        /// Don't sync first.
        #[arg(long)]
        offline: bool,
    },
    /// List a vault's transactions.
    History {
        /// The vault's name or its number in `vault list`.
        vault: String,
        /// Don't sync first.
        #[arg(long)]
        offline: bool,
    },
    /// Print a vault as a `.scruple-vault.json` backup. It holds no secrets, but keep it with
    /// your recovery phrase: without it, one cosigner's words can't rebuild the vault.
    Export {
        /// The vault's name or its number in `vault list`.
        vault: String,
    },
    /// List a vault's coins, to choose which to spend with `vault send --coin`.
    Coins {
        /// The vault's name or its number in `vault list`.
        vault: String,
        /// Don't sync first.
        #[arg(long)]
        offline: bool,
    },
    /// Propose a payment from a vault and sign your part. Pass what it prints to the other
    /// cosigners, as text, a QR code or a file; each signs it with `vault sign`.
    Send {
        /// The vault's name or its number in `vault list`.
        vault: String,
        /// Recipient address.
        address: String,
        /// Amount in XSL (for example 1.5), or "all" to empty the vault.
        amount: String,
        /// Fee rate in grains per byte.
        #[arg(long, default_value_t = 1)]
        fee_rate: u64,
        /// Spend exactly this coin, as `vault coins` shows it; repeat for more.
        #[arg(long = "coin")]
        coins: Vec<String>,
        /// Also save the payment to this file, as Scruple's partial.json.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Don't ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// Check a payment another cosigner proposed, and add your signature.
    Sign {
        /// The payment: an xslms1:p: message, a partial.json file, or - to read standard input.
        payment: String,
        /// Also save the signed payment to this file, as Scruple's partial.json.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Don't ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// Show who has signed a payment. With none given, list this wallet's open payments.
    Status {
        /// Payments, as messages, files or the txid of an open payment. Copies of one payment
        /// signed by different cosigners are combined.
        payments: Vec<String>,
    },
    /// Combine the signed copies of a payment, finish it, and send it.
    Submit {
        /// Payments, as messages, files or the txid of an open payment.
        #[arg(required = true)]
        payments: Vec<String>,
        /// Don't ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// Forget an open payment, so its coins can go into another. Signatures already given
    /// stay valid, so anyone holding enough of them could still send it.
    Cancel {
        /// The payment's txid, or its start, as `vault status` shows it.
        txid: String,
    },
}

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("error: {msg}");
    std::process::exit(1);
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn xsl(grains: u64) -> String {
    let whole = grains / GRAINS_PER_XSL;
    let frac = grains % GRAINS_PER_XSL;
    if frac == 0 {
        format!("{whole} XSL")
    } else {
        let f = format!("{frac:08}");
        format!("{whole}.{} XSL", f.trim_end_matches('0'))
    }
}

fn signed_xsl(net: i128) -> String {
    let sign = if net < 0 { "-" } else { "+" };
    format!("{sign}{}", xsl(net.unsigned_abs() as u64))
}

fn parse_xsl(s: &str) -> Result<u64, String> {
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    if whole.is_empty() && frac.is_empty()
        || frac.len() > 8
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(format!(
            "{s:?} isn't an amount in XSL (up to 8 decimal places)"
        ));
    }
    let whole: u64 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| "amount too large")?
    };
    let frac: u64 = format!("{frac:0<8}").parse().map_err(|_| "bad amount")?;
    whole
        .checked_mul(GRAINS_PER_XSL)
        .and_then(|g| g.checked_add(frac))
        .ok_or_else(|| "amount too large".to_string())
}

fn password(confirm: bool) -> Zeroizing<String> {
    if let Ok(p) = std::env::var("ELECTUARY_PASSWORD") {
        return Zeroizing::new(p);
    }
    let p =
        Zeroizing::new(rpassword::prompt_password("Wallet password: ").unwrap_or_else(|e| fail(e)));
    if confirm {
        if p.chars().count() < 8 {
            fail("use a password of at least 8 characters");
        }
        let again = Zeroizing::new(
            rpassword::prompt_password("Repeat password: ").unwrap_or_else(|e| fail(e)),
        );
        if again != p {
            fail("the passwords don't match");
        }
    }
    p
}

fn ask(question: &str) -> bool {
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    matches!(line.trim(), "y" | "Y" | "yes")
}

fn show_progress(p: Progress) {
    match p {
        Progress::Servers => eprintln!("checking servers..."),
        Progress::Headers { done, total } if done == 0 || done % 10_000 == 0 => {
            eprintln!("headers: {done}/{total}")
        }
        Progress::Keys { done: 0, total } => {
            eprintln!("deriving {total} addresses...")
        }
        Progress::Blocks { done: 0, total } => {
            eprintln!("downloading {total} blocks (matches plus decoys)...")
        }
        _ => {}
    }
}

struct Session {
    path: PathBuf,
    password: Zeroizing<String>,
    contents: Contents,
    network: Network,
}

impl Session {
    fn open(cli: &Cli, network: Network) -> Self {
        let path = wallet_path(cli, network);
        if !path.exists() {
            fail(format!(
                "no wallet at {}; run `electuary-wallet create` or `restore` first",
                path.display()
            ));
        }
        let password = password(false);
        let contents = store::load(&path, &password).unwrap_or_else(|e| fail(e));
        if contents.state.network != network.name() {
            fail(format!(
                "{} is a {} wallet",
                path.display(),
                contents.state.network
            ));
        }
        Self {
            path,
            password,
            contents,
            network,
        }
    }

    fn save(&self) {
        store::save(&self.path, &self.password, &self.contents).unwrap_or_else(|e| fail(e));
    }

    fn seed(&self) -> MasterSeed {
        MasterSeed::from_phrase(&self.contents.phrase).unwrap_or_else(|e| fail(e))
    }

    fn servers(&self) -> Vec<HttpServer> {
        self.contents
            .servers
            .iter()
            .map(|u| HttpServer::new(u))
            .collect()
    }

    /// Sync and save, or stop with the error. The state changes only if the whole sync succeeds.
    async fn sync(&mut self) {
        self.try_sync().await.unwrap_or_else(|e| fail(e));
    }

    /// Sync and save. The state changes only if the whole sync succeeds.
    async fn try_sync(&mut self) -> Result<(), Error> {
        let mut state: WalletState = self.contents.state.clone();
        let opts = SyncOptions {
            now: now(),
            decoys_per_match: 1,
            checkpoints: release_checkpoints(self.network),
        };
        let report = sync(
            &mut state,
            &self.seed(),
            &self.servers(),
            &opts,
            &mut OsRng,
            show_progress,
        )
        .await?;
        for w in &report.warnings {
            eprintln!("warning: {w}");
        }
        if report.reorged_blocks > 0 {
            eprintln!("note: a reorg replaced {} blocks", report.reorged_blocks);
        }
        eprintln!(
            "synced to block {} ({} matching blocks, {} decoys, {} new transactions, {} unconfirmed)",
            report.tip_height,
            report.matched_blocks,
            report.decoy_blocks,
            report.new_txs,
            report.unconfirmed_txs
        );
        self.contents.state = state;
        self.save();
        Ok(())
    }
}

fn wallet_path(cli: &Cli, network: Network) -> PathBuf {
    cli.wallet.clone().unwrap_or_else(|| {
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("electuary")
            .join(format!("{}.wallet", network.name()))
    })
}

/// Stop on server URLs that can't work, and warn about unencrypted ones.
fn checked_servers(servers: Vec<String>) -> Vec<String> {
    for url in &servers {
        match http::check_url(url) {
            Ok(None) => {}
            Ok(Some(warning)) => eprintln!("warning: {warning}"),
            Err(e) => fail(e),
        }
    }
    servers
}

fn new_wallet(
    cli: &Cli,
    network: Network,
    phrase: Zeroizing<String>,
    servers: Vec<String>,
    birthday: Option<u64>,
) -> Session {
    let path = wallet_path(cli, network);
    if path.exists() {
        fail(format!(
            "{} already exists; move it away first",
            path.display()
        ));
    }
    MasterSeed::from_phrase(&phrase).unwrap_or_else(|e| fail(e));
    let servers = checked_servers(servers);
    let password = password(true);
    let session = Session {
        path,
        password,
        contents: Contents {
            phrase,
            servers,
            state: WalletState {
                birthday,
                ..WalletState::new(network)
            },
        },
        network,
    };
    session.save();
    eprintln!("wallet saved to {}", session.path.display());
    session
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let network = Network::from_name(&cli.network)
        .unwrap_or_else(|| fail(format!("unknown network {:?}", cli.network)));

    match &cli.command {
        Command::Create { servers } => {
            let mut entropy = [0u8; 32];
            OsRng.fill_bytes(&mut entropy);
            let phrase = Zeroizing::new(phrase_from_entropy(&entropy));
            entropy.zeroize();
            out!("Your recovery phrase. Write it down and keep it offline; anyone with it can spend your coins:\n\n{}\n", phrase.as_str());
            let birthday = new_wallet_birthday(network);
            if birthday > 0 {
                out!("Birthday: block {birthday}. Note it with the phrase; restoring with --birthday {birthday} is faster.\n");
            }
            let mut s = new_wallet(&cli, network, phrase, servers.clone(), Some(birthday));
            s.sync().await;
        }
        Command::Restore { servers, birthday } => {
            let typed = Zeroizing::new(if std::io::stdin().is_terminal() {
                rpassword::prompt_password("Recovery phrase (input hidden): ")
                    .unwrap_or_else(|e| fail(e))
            } else {
                let mut line = String::new();
                std::io::stdin()
                    .lock()
                    .read_line(&mut line)
                    .unwrap_or_else(|e| fail(e));
                line
            });
            let phrase = Zeroizing::new(
                typed
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase(),
            );
            if birthday.is_none() {
                eprintln!("no birthday given, so the restore checks every block since the first");
            }
            let mut s = new_wallet(&cli, network, phrase, servers.clone(), *birthday);
            s.sync().await;
            print_balance(&s);
        }
        Command::Sync => Session::open(&cli, network).sync().await,
        Command::Balance { offline } => {
            let mut s = Session::open(&cli, network);
            if !offline {
                s.sync().await;
            }
            print_balance(&s);
        }
        Command::History { offline } => {
            let mut s = Session::open(&cli, network);
            if !offline {
                s.sync().await;
            }
            print_history(s.contents.state.history());
        }
        Command::Receive { offline, index } => {
            let mut s = Session::open(&cli, network);
            if !offline {
                s.sync().await;
            }
            let index = index.unwrap_or_else(|| s.contents.state.next_unused(0));
            let key = s
                .contents
                .state
                .keys
                .iter()
                .find(|k| k.index == index)
                .unwrap_or_else(|| fail("no receive address derived yet; run sync"));
            out!("{}", format_address(s.network, 1, &key.addr_hash()));
        }
        Command::Send {
            address,
            amount,
            fee_rate,
            yes,
        } => {
            let to = parse_address(address, network).unwrap_or_else(|e| fail(e));
            let amount = if amount == "all" {
                Amount::All
            } else {
                Amount::Exact(parse_xsl(amount).unwrap_or_else(|e| fail(e)))
            };
            let mut s = Session::open(&cli, network);
            s.sync().await;
            let payment = build_payment(
                &s.contents.state,
                &s.seed(),
                &to,
                amount,
                *fee_rate,
                &mut OsRng,
            )
            .unwrap_or_else(|e| fail(e));
            let raw = payment.tx.to_bytes();
            out!(
                "Send {} to {}\nFee {} ({} bytes), change {}",
                xsl(payment.amount),
                format_address(network, to.version, &to.hash),
                xsl(payment.fee),
                raw.len(),
                xsl(payment.change)
            );
            if !yes && !ask("Send it?") {
                fail("cancelled");
            }
            submit(&mut s, &payment.tx).await;
        }
        Command::Addresses => {
            let s = Session::open(&cli, network);
            let used = s.contents.state.used_indices();
            for k in &s.contents.state.keys {
                let hash = k.addr_hash();
                out!(
                    "{:>5}  {}  {}  {}",
                    k.index,
                    if used.contains(&k.index) {
                        "used  "
                    } else {
                        "unused"
                    },
                    hex::encode(hash),
                    format_address(network, 1, &hash)
                );
            }
        }
        Command::Servers { set } => {
            let mut s = Session::open(&cli, network);
            if !set.is_empty() {
                s.contents.servers = checked_servers(set.clone());
                s.save();
            }
            for url in &s.contents.servers {
                out!("{url}");
            }
        }
        Command::ForgetPending => {
            let mut s = Session::open(&cli, network);
            let n = s.contents.state.pending.len();
            s.contents.state.pending.clear();
            s.save();
            out!("forgot {n} pending transactions");
        }
        Command::Watch => watch(Session::open(&cli, network)).await,
        Command::Vault { command } => vault_command(&cli, network, command).await,
        Command::Bump {
            txid,
            fee_rate,
            yes,
        } => {
            let old = electuary_xsl::hash_from_hex(txid.trim())
                .unwrap_or_else(|| fail("give the txid as 64 hex characters"));
            let mut s = Session::open(&cli, network);
            s.sync().await;
            let fb = build_bump(&s.contents.state, &s.seed(), &old, *fee_rate, &mut OsRng)
                .unwrap_or_else(|e| fail(e));
            let raw = fb.bump.to_bytes();
            let size = fb.bump.tx.to_bytes().len();
            out!(
                "Raise the fee from {} to {} ({} bytes){}",
                xsl(fb.old_fee),
                xsl(fb.fee),
                size,
                if fb.added_coins > 0 {
                    format!(", adding {} of your coins", fb.added_coins)
                } else {
                    ", taken from your change".to_string()
                }
            );
            if !yes && !ask("Bump it?") {
                fail("cancelled");
            }
            let mut accepted = Vec::new();
            for server in s.servers() {
                match server::submit_bump(&server, &raw).await {
                    Ok(_) => accepted.push(server.label()),
                    Err(e) => eprintln!("warning: {e}"),
                }
            }
            if accepted.is_empty() {
                fail("no server accepted the bump; the old transaction still stands");
            }
            s.contents
                .state
                .replace_pending(&old, fb.bump.tx.to_bytes(), now());
            s.save();
            out!(
                "bumped: new txid {} (accepted by {})",
                hex::encode(fb.bump.tx.txid()),
                accepted.join(", ")
            );
        }
    }
}

/// Send a signed transaction through every server, and keep it as pending.
async fn submit(s: &mut Session, tx: &Transaction) {
    let raw = tx.to_bytes();
    let mut accepted = Vec::new();
    for server in s.servers() {
        match server::submit_tx(&server, &raw).await {
            Ok(_) => accepted.push(server.label()),
            Err(e) => eprintln!("warning: {e}"),
        }
    }
    if accepted.is_empty() {
        fail("no server accepted the transaction; nothing was sent");
    }
    s.contents.state.pending.push(PendingTx {
        raw,
        sent_at: now(),
    });
    s.save();
    out!(
        "sent: txid {} (accepted by {})",
        hex::encode(tx.txid()),
        accepted.join(", ")
    );
}

/// A random delay of `min` to `max` seconds, so a wallet's requests don't line up with the
/// stream message that prompted them.
async fn random_delay(min: u64, max: u64) {
    let ms = min * 1000 + u64::from(OsRng.next_u32()) % ((max - min) * 1000 + 1);
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
}

/// Follow one server's live stream, reconnecting as needed.
async fn watch(mut s: Session) -> ! {
    s.sync().await;
    print_balance(&s);
    loop {
        let servers = s.servers();
        let server = &servers[OsRng.next_u32() as usize % servers.len()];
        let mut rx = match server.stream().await {
            Ok(rx) => rx,
            Err(e) => {
                eprintln!("warning: {e}");
                random_delay(5, 30).await;
                continue;
            }
        };
        eprintln!("watching {} (Ctrl-C to stop)", server.label());
        while let Some(msg) = rx.recv().await {
            let before = s.contents.state.balance().ok();
            match msg {
                StreamMessage::Block { .. } | StreamMessage::Reorg { .. } => {
                    // Every wallet syncs on a new block, so this request says nothing about
                    // this one. Catch up on anything queued first.
                    while let Ok(m) = rx.try_recv() {
                        if let StreamMessage::Mempool(b) = m {
                            take_batch(&mut s, &b);
                        }
                    }
                    random_delay(1, 5).await;
                    if let Err(e) = s.try_sync().await {
                        eprintln!("warning: {e}");
                    }
                }
                StreamMessage::Mempool(b) => {
                    if take_batch(&mut s, &b) {
                        random_delay(2, 10).await;
                        if let Err(e) = s.try_sync().await {
                            eprintln!("warning: {e}");
                        }
                    }
                }
                StreamMessage::DsProofAlert(a) => {
                    if let Some(msg) = alert_concerns(&s.contents.state, &a) {
                        eprintln!("warning: {msg}");
                    }
                }
                StreamMessage::Evict(txids) => {
                    let state = &mut s.contents.state;
                    let n = state.unconfirmed.len();
                    state.unconfirmed.retain(|raw| {
                        Transaction::from_bytes(raw).is_ok_and(|t| !txids.contains(&t.txid()))
                    });
                    if state.unconfirmed.len() != n {
                        s.save();
                    }
                }
                _ => {}
            }
            if s.contents.state.balance().ok() != before {
                print_balance(&s);
            }
        }
        eprintln!("lost the connection to {}; reconnecting", server.label());
        random_delay(2, 10).await;
        if let Err(e) = s.try_sync().await {
            eprintln!("warning: {e}");
        }
    }
}

/// Add a live mempool batch's transactions to the wallet. Returns true if the batch is a
/// matching filter, which needs a sync to fetch.
fn take_batch(s: &mut Session, batch: &electuary_protocol::MempoolBatch) -> bool {
    match match_batch(&s.contents.state, batch) {
        Ok(BatchMatch::Found(txs)) => {
            let state = &mut s.contents.state;
            let known: std::collections::HashSet<_> = state
                .unconfirmed
                .iter()
                .chain(state.pending.iter().map(|p| &p.raw))
                .chain(state.txs.iter().map(|t| &t.raw))
                .cloned()
                .collect();
            let new: Vec<Vec<u8>> = txs.into_iter().filter(|t| !known.contains(t)).collect();
            if !new.is_empty() {
                state.unconfirmed.extend(new);
                s.save();
            }
            false
        }
        Ok(BatchMatch::Fetch) => true,
        Ok(BatchMatch::Nothing) => false,
        Err(e) => {
            eprintln!("warning: {e}");
            false
        }
    }
}

/// The vault a user named, by name or by its number in `vault list`.
fn pick_vault(s: &Session, which: &str) -> usize {
    let vaults = &s.contents.state.vaults;
    if let Ok(n) = which.parse::<usize>() {
        if (1..=vaults.len()).contains(&n) {
            return n - 1;
        }
    }
    let found: Vec<usize> = (0..vaults.len())
        .filter(|&i| vaults[i].vault.name.eq_ignore_ascii_case(which))
        .collect();
    match found.as_slice() {
        [one] => *one,
        [] => fail(format!("no vault called {which:?}; see `vault list`")),
        _ => fail(format!(
            "several vaults are called {which:?}; use the number from `vault list`"
        )),
    }
}

fn describe_vault(s: &Session, v: usize) -> String {
    let wv = &s.contents.state.vaults[v];
    let vault = &wv.vault;
    let role = match wv.me {
        Some(i) => format!("you are cosigner {:?}", vault.cosigners[i].label),
        None => "watch-only: this wallet's words aren't one of its cosigners".to_string(),
    };
    format!(
        "{}. {} ({}-of-{}, security code {}): {role}",
        v + 1,
        vault.name,
        vault.threshold,
        vault.cosigners.len(),
        vault.security_code(s.network)
    )
}

async fn vault_command(cli: &Cli, network: Network, command: &VaultCommand) {
    let mut s = Session::open(cli, network);
    match command {
        VaultCommand::Import { file } => {
            let text = if file.as_os_str() == "-" {
                let mut t = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut t)
                    .unwrap_or_else(|e| fail(e));
                t
            } else {
                std::fs::read_to_string(file)
                    .unwrap_or_else(|e| fail(format!("{}: {e}", file.display())))
            };
            let rescan = s.contents.state.base() > 0;
            let seed = s.seed();
            let (v, joined) = pairing::import(&mut s.contents.state, &seed, network, &text)
                .unwrap_or_else(|e| fail(e));
            s.save();
            out!("added {}", describe_vault(&s, v));
            if joined {
                out!("It holds your keys as you sent them, and matches the invite you joined.");
            }
            out!("Check that every cosigner sees the same security code.");
            if rescan && !joined {
                out!("The vault may be older than this wallet, so the sync starts again from the first block.");
            }
            s.sync().await;
            print_balance(&s);
        }
        VaultCommand::Create {
            name,
            threshold,
            cosigners,
            label,
            pool,
        } => {
            let seed = s.seed();
            let new = pairing::NewVault {
                name: name.clone(),
                threshold: *threshold,
                total: *cosigners,
                label: label.clone(),
                pool_size: *pool,
            };
            eprintln!("deriving your {pool} vault keys...");
            let n = pairing::create(
                &mut s.contents.state,
                &seed,
                network,
                new,
                &key_progress(u32::from(*pool)),
                &mut OsRng,
            )
            .unwrap_or_else(|e| fail(e));
            s.save();
            let setup = &s.contents.state.setups[n];
            out!(
                "Making {:?}, {} of {}. Send this invite to the other {} cosigners:",
                setup.invite.name,
                setup.invite.threshold,
                setup.invite.total,
                setup.invite.total - 1
            );
            let msg = setup.invite.to_xslms(network).unwrap_or_else(|e| fail(e));
            out!("\n{msg}\n");
            print_qr(
                &msg,
                "Scan it with a cosigner's Scruple phone app, or pass on the text above.",
            );
            eprintln!("Each joins with `vault join`, or in Scruple's phone app. Add each reply with `vault add`.");
        }
        VaultCommand::Add { reply, out } => {
            let text = read_arg(reply);
            let seed = s.seed();
            let added = pairing::add_reply(&mut s.contents.state, &seed, network, &text)
                .unwrap_or_else(|e| fail(e));
            match added {
                pairing::Added::Waiting { setup, label } => {
                    s.save();
                    let st = &s.contents.state.setups[setup];
                    out!(
                        "{label:?} joined {:?}: {} of {} cosigners are in.",
                        st.invite.name,
                        st.replies.len(),
                        st.invite.total
                    );
                }
                pairing::Added::Done { vault, message } => {
                    write_out(out, &message);
                    s.save();
                    out!("finished {}", describe_vault(&s, vault));
                    if out.as_os_str() != "-" {
                        out!(
                            "Send {} to every cosigner. They add it with `vault import`, or paste it into Scruple's wallet.",
                            out.display()
                        );
                    }
                    out!("Check that every cosigner sees the same security code before anyone pays into it.");
                }
            }
        }
        VaultCommand::Join {
            invite,
            label,
            out,
            yes,
        } => {
            let invite =
                pairing::parse_invite(&read_arg(invite), network).unwrap_or_else(|e| fail(e));
            out!(
                "{:?} invites you to {:?}: {} signatures of {} cosigners, {} addresses.",
                invite.label,
                invite.name,
                invite.threshold,
                invite.total,
                invite.pool_size
            );
            if invite.callback.is_some() {
                out!("It offers a local network address for the reply. Electuary doesn't use it: paste the reply into the creator's wallet instead.");
            }
            let state = &s.contents.state;
            let again = state.joins.iter().any(|j| j.invite == invite);
            if !again && pairing::account_in_use(state, invite.account) {
                out!(
                    "Warning: another of your vaults uses the same keys (account {}), so payments from the two could be linked on chain.",
                    invite.account
                );
            }
            if !again && invite.account == 0 {
                out!("Note: vaults made in Scruple's desktop wallet start their keys at your wallet's own first key, so a payment from the vault's first address could be linked to one from your wallet's first address.");
            }
            if !again && !yes && !ask("Join it?") {
                fail("not joined");
            }
            let seed = s.seed();
            if !again {
                eprintln!("deriving your {} vault keys...", invite.pool_size);
            }
            let msg = pairing::join(
                &mut s.contents.state,
                &seed,
                network,
                &invite,
                label.clone(),
                &key_progress(u32::from(invite.pool_size)),
                &mut OsRng,
            )
            .unwrap_or_else(|e| fail(e));
            write_out(out, &msg);
            s.save();
            if out.as_os_str() != "-" {
                out!(
                    "Send {} to {:?}. In Scruple's wallet they paste its contents where it asks for a reply.",
                    out.display(),
                    invite.label
                );
            }
            out!("Then add the finished vault they send with `vault import`.");
        }
        VaultCommand::Setups => {
            let state = &s.contents.state;
            if state.setups.is_empty() && state.joins.is_empty() {
                out!("none; start one with `vault create`, or join one with `vault join`");
            }
            let mut n = 0;
            for st in &state.setups {
                n += 1;
                let names: Vec<String> = st
                    .replies
                    .iter()
                    .map(|r| format!("{:?}", r.label))
                    .collect();
                out!(
                    "{n}. making {:?}, {} of {}: {} of {} in ({})",
                    st.invite.name,
                    st.invite.threshold,
                    st.invite.total,
                    st.replies.len(),
                    st.invite.total,
                    names.join(", ")
                );
                out!(
                    "   invite: {}",
                    st.invite.to_xslms(network).unwrap_or_else(|e| fail(e))
                );
            }
            for j in &state.joins {
                n += 1;
                out!(
                    "{n}. joined {:?} from {:?}, waiting for the finished vault",
                    j.invite.name,
                    j.invite.label
                );
            }
        }
        VaultCommand::Abandon { number } => {
            let state = &mut s.contents.state;
            let setups = state.setups.len();
            match number.checked_sub(1) {
                Some(i) if i < setups => {
                    let st = state.setups.remove(i);
                    out!("stopped making {:?}", st.invite.name);
                }
                Some(i) if i - setups < state.joins.len() => {
                    let j = state.joins.remove(i - setups);
                    out!("forgot the invite to {:?}", j.invite.name);
                }
                _ => fail("no such setup; see `vault setups`"),
            }
            s.save();
        }
        VaultCommand::List { offline } => {
            if !offline {
                s.sync().await;
            }
            if s.contents.state.vaults.is_empty() {
                out!("no vaults; add one with `vault import`");
            }
            for v in 0..s.contents.state.vaults.len() {
                out!("{}", describe_vault(&s, v));
                print_account(&s, Account::Vault(v), "   ");
            }
        }
        VaultCommand::Receive { vault, offline } => {
            let v = pick_vault(&s, vault);
            if !offline {
                s.sync().await;
            }
            let state = &s.contents.state;
            let index = state
                .next_unused_in(Account::Vault(v), 0)
                .unwrap_or_else(|| fail("every address in this vault's pool has been used"));
            let hash = state.vaults[v].vault.addr_hash_at(index);
            out!("{}", format_address(s.network, 2, &hash));
        }
        VaultCommand::History { vault, offline } => {
            let v = pick_vault(&s, vault);
            if !offline {
                s.sync().await;
            }
            print_history(s.contents.state.history_in(Account::Vault(v)));
        }
        VaultCommand::Export { vault } => {
            let v = pick_vault(&s, vault);
            out!(
                "{}",
                backup_json(&s.contents.state.vaults[v].vault, network, now())
            );
        }
        VaultCommand::Coins { vault, offline } => {
            let v = pick_vault(&s, vault);
            if !offline {
                s.sync().await;
            }
            let state = &s.contents.state;
            let held: Vec<OutPoint> = state.vaults[v]
                .open
                .iter()
                .flat_map(|p| p.inputs.iter().map(|i| i.outpoint))
                .collect();
            let mut any = false;
            for c in state.coins_in(Account::Vault(v)) {
                let (Some(op), Spent::No) = (c.outpoint, c.spent) else {
                    continue;
                };
                any = true;
                let note = if held.contains(&op) {
                    "  (in an open payment)"
                } else {
                    ""
                };
                out!(
                    "{:<18} {:>20}  address {}{note}",
                    format!("{}:{}:{}", op.height, op.tx_index, op.out_index),
                    xsl(c.output.amount),
                    c.key_index
                );
            }
            if !any {
                out!("no confirmed coins");
            }
        }
        VaultCommand::Send {
            vault,
            address,
            amount,
            fee_rate,
            coins,
            out,
            yes,
        } => {
            let v = pick_vault(&s, vault);
            let to = parse_address(address, network).unwrap_or_else(|e| fail(e));
            let amount = if amount == "all" {
                Amount::All
            } else {
                Amount::Exact(parse_xsl(amount).unwrap_or_else(|e| fail(e)))
            };
            let only: Vec<OutPoint> = coins
                .iter()
                .map(|c| parse_outpoint(c).unwrap_or_else(|e| fail(e)))
                .collect();
            s.sync().await;
            let proposal = cosign::propose(
                &s.contents.state,
                v,
                &to,
                amount,
                *fee_rate,
                (!only.is_empty()).then_some(only.as_slice()),
            )
            .unwrap_or_else(|e| fail(e));
            out!(
                "Pay {} to {} from vault {}\nFee {} ({} bytes), change {} back to the vault",
                xsl(proposal.amount),
                format_address(network, to.version, &to.hash),
                s.contents.state.vaults[v].vault.name,
                xsl(proposal.fee),
                proposal.size,
                xsl(proposal.change)
            );
            let can_sign = s.contents.state.vaults[v].me.is_some();
            let question = if can_sign {
                "Propose it and sign your part?"
            } else {
                "This wallet only watches the vault. Propose it unsigned?"
            };
            if !yes && !ask(question) {
                fail("cancelled");
            }
            let mut payment = proposal.payment;
            if can_sign {
                cosign::sign(&s.contents.state, &s.seed(), &mut payment, &mut OsRng)
                    .unwrap_or_else(|e| fail(e));
            }
            cosign::remember(&mut s.contents.state, &payment);
            s.save();
            show_payment(&s, &payment, out.as_deref());
        }
        VaultCommand::Sign { payment, out, yes } => {
            let mut payment = read_payments(&s, std::slice::from_ref(payment));
            s.sync().await;
            if let Some(open) = cosign::open_payment(&s.contents.state, &payment.txid()) {
                let _ = payment.merge(&open.clone());
            }
            let review = cosign::review(&s.contents.state, &payment).unwrap_or_else(|e| fail(e));
            show_review(&s, &review);
            if s.contents.state.vaults[review.vault].me.is_none() {
                fail("this wallet only watches the vault, so it can't sign");
            }
            let question = if review.warnings.is_empty() {
                "Sign it?"
            } else {
                "Sign it anyway?"
            };
            if !yes && !ask(question) {
                fail("cancelled");
            }
            let added = cosign::sign(&s.contents.state, &s.seed(), &mut payment, &mut OsRng)
                .unwrap_or_else(|e| fail(e));
            if added == 0 {
                eprintln!("note: you had already signed this payment");
            }
            cosign::remember(&mut s.contents.state, &payment);
            s.save();
            show_payment(&s, &payment, out.as_deref());
        }
        VaultCommand::Status { payments } => {
            if payments.is_empty() {
                let mut any = false;
                for wv in &s.contents.state.vaults {
                    for p in &wv.open {
                        any = true;
                        out!("vault {}: payment {}", wv.vault.name, hex::encode(p.txid()));
                        if let Ok(review) = cosign::review(&s.contents.state, p) {
                            print_signers(&s, &review, "   ");
                        }
                    }
                }
                if !any {
                    out!("no open payments");
                }
            } else {
                let payment = read_payments(&s, payments);
                out!("payment {}", hex::encode(payment.txid()));
                let review =
                    cosign::review(&s.contents.state, &payment).unwrap_or_else(|e| fail(e));
                show_review(&s, &review);
            }
        }
        VaultCommand::Submit { payments, yes } => {
            let mut payment = read_payments(&s, payments);
            s.sync().await;
            if let Some(open) = cosign::open_payment(&s.contents.state, &payment.txid()) {
                let _ = payment.merge(&open.clone());
            }
            let review = cosign::review(&s.contents.state, &payment).unwrap_or_else(|e| fail(e));
            show_review(&s, &review);
            let tx = cosign::finish(&s.contents.state, &payment).unwrap_or_else(|e| fail(e));
            let question = if review.warnings.is_empty() {
                "Send it?"
            } else {
                "Send it anyway?"
            };
            if !yes && !ask(question) {
                fail("cancelled");
            }
            cosign::forget(&mut s.contents.state, &payment.txid());
            submit(&mut s, &tx).await;
        }
        VaultCommand::Cancel { txid } => {
            let want = txid.trim().to_ascii_lowercase();
            let found: Vec<_> = s
                .contents
                .state
                .vaults
                .iter()
                .flat_map(|v| &v.open)
                .map(PartialTx::txid)
                .filter(|t| want.len() >= 4 && hex::encode(t).starts_with(&want))
                .collect();
            match found.as_slice() {
                [one] => {
                    cosign::forget(&mut s.contents.state, one);
                    s.save();
                    out!(
                        "forgot payment {}; its coins can go into another",
                        hex::encode(one)
                    );
                }
                [] => fail("no open payment has that txid; see `vault status`"),
                _ => fail("several open payments start like that; give more of the txid"),
            }
        }
    }
}

/// A coin as `vault coins` prints it: `height:tx_index:out_index`.
fn parse_outpoint(s: &str) -> Result<OutPoint, String> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    let bad = || format!("{s:?} isn't a coin; give it as `vault coins` shows it, like 1234:1:0");
    let [h, t, o] = parts.as_slice() else {
        return Err(bad());
    };
    Ok(OutPoint {
        height: h.parse().map_err(|_| bad())?,
        tx_index: t.parse().map_err(|_| bad())?,
        out_index: o.parse().map_err(|_| bad())?,
    })
}

/// Read payments given as messages, files, standard input or open payments' txids, and
/// combine them into one.
fn read_payments(s: &Session, args: &[String]) -> PartialTx {
    let mut combined: Option<PartialTx> = None;
    for arg in args {
        let p = if let Some(open) = electuary_xsl::hash_from_hex(arg.trim())
            .and_then(|t| cosign::open_payment(&s.contents.state, &t))
        {
            open.clone()
        } else {
            let text = if arg == "-" {
                let mut t = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut t)
                    .unwrap_or_else(|e| fail(e));
                t
            } else if std::path::Path::new(arg).is_file() {
                std::fs::read_to_string(arg).unwrap_or_else(|e| fail(format!("{arg}: {e}")))
            } else {
                arg.clone()
            };
            cosign::parse_payment(&text, s.network).unwrap_or_else(|e| fail(e))
        };
        match &mut combined {
            None => combined = Some(p),
            Some(c) => {
                c.merge(&p).unwrap_or_else(|e| fail(e));
            }
        }
    }
    combined.unwrap_or_else(|| fail("give a payment"))
}

/// Who has signed, by cosigner name, and what's still needed.
fn print_signers(s: &Session, review: &Review, indent: &str) {
    let state = &s.contents.state;
    let vault = &state.vaults[review.vault].vault;
    let owned = state.owned(Account::Vault(review.vault));
    let vault_addrs: Vec<_> = review
        .progress
        .iter()
        .filter(|p| owned.contains_key(&p.addr_hash))
        .collect();
    let signed_all = |c: usize| {
        vault_addrs.iter().all(|p| {
            p.signed
                .iter()
                .any(|pk| cosign::cosigner_of(state, review.vault, &p.addr_hash, pk) == Some(c))
        })
    };
    let names: Vec<&str> = (0..vault.cosigners.len())
        .filter(|&c| signed_all(c))
        .map(|c| vault.cosigners[c].label.as_str())
        .collect();
    let done = review.progress.iter().all(|p| p.done());
    out!(
        "{indent}signed by {} of the {} needed{}",
        names.len(),
        vault.threshold,
        if names.is_empty() {
            String::new()
        } else {
            format!(": {}", names.join(", "))
        }
    );
    if done {
        out!(
            "{indent}It has every signature it needs. Anyone can now send it with `vault submit`."
        );
    }
}

/// What a payment does, before a cosigner signs or sends it.
fn show_review(s: &Session, review: &Review) {
    let state = &s.contents.state;
    out!("From vault {}:", state.vaults[review.vault].vault.name);
    for o in &review.paid {
        out!(
            "  pay {} to {}",
            xsl(o.amount),
            format_address(s.network, o.addr_version, &o.addr_hash)
        );
    }
    if review.change > 0 {
        out!("  change {} back to the vault", xsl(review.change));
    }
    out!(
        "  fee {} ({} bytes, {} grains a byte)",
        xsl(review.fee),
        review.size,
        review.fee / review.size.max(1) as u64
    );
    print_signers(s, review, "  ");
    for w in &review.warnings {
        eprintln!("warning: {w}");
    }
}

/// Print a payment for the other cosigners: as a message, as a QR code when it fits in one and
/// someone is looking, and as a file if asked.
fn show_payment(s: &Session, payment: &PartialTx, file: Option<&std::path::Path>) {
    let msg = payment.to_xslms(s.network).unwrap_or_else(|e| fail(e));
    let review = cosign::review(&s.contents.state, payment).ok();
    if let Some(r) = &review {
        print_signers(s, r, "");
    }
    if let Some(path) = file {
        std::fs::write(path, cosign::payment_json(payment) + "\n")
            .unwrap_or_else(|e| fail(format!("{}: {e}", path.display())));
        eprintln!("saved to {}", path.display());
    }
    out!("\n{msg}\n");
    print_qr(
        &msg,
        "Scan it with a cosigner's Scruple wallet, or pass on the text above.",
    );
    if !review.is_some_and(|r| r.progress.iter().all(|p| p.done())) {
        eprintln!(
            "Pass it to another cosigner to sign with `vault sign`, or in their Scruple wallet."
        );
    }
}

/// A message given on the command line: the text itself, a file holding it, or - for standard
/// input.
fn read_arg(arg: &str) -> String {
    if arg == "-" {
        let mut t = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut t).unwrap_or_else(|e| fail(e));
        t
    } else if std::path::Path::new(arg).is_file() {
        std::fs::read_to_string(arg).unwrap_or_else(|e| fail(format!("{arg}: {e}")))
    } else {
        arg.to_string()
    }
}

/// Write a message to `path`, or standard output for -. An existing file is only replaced by
/// the same message, so nothing else gets overwritten.
fn write_out(path: &std::path::Path, msg: &str) {
    if path.as_os_str() == "-" {
        out!("{msg}");
        return;
    }
    if let Ok(old) = std::fs::read_to_string(path) {
        if old.trim() != msg {
            fail(format!(
                "{} already exists; choose another file with --out",
                path.display()
            ));
        }
    }
    std::fs::write(path, format!("{msg}\n"))
        .unwrap_or_else(|e| fail(format!("{}: {e}", path.display())));
}

/// Report key derivation on a terminal.
fn key_progress(total: u32) -> impl Fn(u32) + Sync {
    let show = std::io::stderr().is_terminal();
    move |done| {
        if show && (done % 25 == 0 || done == total) {
            eprint!("\r{done}/{total}");
            if done == total {
                eprintln!();
            }
        }
    }
}

/// Draw `msg` as a QR code on the terminal, if it fits in one.
fn print_qr(msg: &str, hint: &str) {
    if !std::io::stderr().is_terminal() {
        return;
    }
    match qrcode::QrCode::with_error_correction_level(msg, qrcode::EcLevel::L) {
        Ok(code) => {
            // Light modules drawn solid, for the usual dark terminal.
            let art = code
                .render::<qrcode::render::unicode::Dense1x2>()
                .dark_color(qrcode::render::unicode::Dense1x2::Light)
                .light_color(qrcode::render::unicode::Dense1x2::Dark)
                .quiet_zone(true)
                .build();
            eprintln!("{art}");
            eprintln!("{hint}");
        }
        Err(_) => {
            eprintln!("too big for one QR code: pass on the text above, or save it with --out")
        }
    }
}

fn print_history(history: Vec<HistoryEntry>) {
    if history.is_empty() {
        out!("no transactions yet");
    }
    for h in history {
        let when = h
            .height
            .map_or("pending".to_string(), |h| format!("block {h}"));
        let kind = if h.coinbase { " (mined)" } else { "" };
        out!(
            "{when:>14}  {:>20}  {}{kind}",
            signed_xsl(h.net),
            hex::encode(h.txid)
        );
    }
}

fn print_account(s: &Session, account: Account, indent: &str) {
    let b = s
        .contents
        .state
        .balance_in(account)
        .unwrap_or_else(|e| fail(e));
    out!("{indent}spendable: {}", xsl(b.spendable));
    if b.immature > 0 {
        out!(
            "{indent}immature (mined, not yet spendable): {}",
            xsl(b.immature)
        );
    }
    if b.incoming > 0 {
        out!("{indent}incoming, unconfirmed: {}", xsl(b.incoming));
    }
    if b.outgoing > 0 {
        out!("{indent}outgoing, unconfirmed: {}", xsl(b.outgoing));
    }
}

fn print_balance(s: &Session) {
    print_account(s, Account::Wallet, "");
    for (v, wv) in s.contents.state.vaults.iter().enumerate() {
        let b = s
            .contents
            .state
            .balance_in(Account::Vault(v))
            .unwrap_or_else(|e| fail(e));
        out!(
            "vault {}: {} spendable{}",
            wv.vault.name,
            xsl(b.spendable),
            if b.incoming > 0 {
                format!(", {} incoming", xsl(b.incoming))
            } else {
                String::new()
            }
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_parse_exactly() {
        assert_eq!(parse_xsl("1"), Ok(100_000_000));
        assert_eq!(parse_xsl("1.5"), Ok(150_000_000));
        assert_eq!(parse_xsl("0.00000001"), Ok(1));
        assert_eq!(parse_xsl(".25"), Ok(25_000_000));
        assert!(parse_xsl("0.000000001").is_err());
        assert!(parse_xsl("1,5").is_err());
        assert!(parse_xsl("").is_err());
        assert!(parse_xsl("-1").is_err());
        assert_eq!(xsl(150_000_000), "1.5 XSL");
        assert_eq!(xsl(1), "0.00000001 XSL");
    }
}
