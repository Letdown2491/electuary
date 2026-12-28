//! Sync against in-memory servers, including ones that lie.

use std::cell::{Cell, RefCell};
use std::task::Poll;

use electuary_client::state::WalletState;
use electuary_client::sync::MAX_REQUESTS;
use electuary_client::{
    build_payment, check_server, sync, Amount, Error, Server, SyncOptions, SyncReport,
};
use electuary_client::{Checkpoint, KEEP_BLOCKS};
use electuary_protocol::{
    encode_alerts, encode_checkpoints, encode_filter_bundle, encode_filter_header, encode_mempool,
    encode_tx_list, published_bundles, BatchBody, BlockEntry, DsProofAlert, Fees, MempoolBatch,
    Page, Status, Tip, PAGE_SIZE,
};
use electuary_xsl::address::Address;
use electuary_xsl::filter::{
    block_filter, block_filter_elements, build_filter, filter_hash, filter_header,
    mempool_filter_key, BUNDLE_SIZE, GENESIS_PREV_FILTER_HEADER,
};
use electuary_xsl::keys::MasterSeed;
use electuary_xsl::params::{Network, BLOCK_REWARD};
use electuary_xsl::pow::next_target_bits;
use electuary_xsl::types::{Block, BlockHeader, Output, Transaction};
use electuary_xsl::vault::{Cosigner, CosignerRole, Vault};
use electuary_xsl::Hash32;
use rand_chacha::ChaCha20Rng;
use rand_core::SeedableRng;

const PHRASE: &str = "legal winner thank year wave sausage worth useful legal winner thank \
    year wave sausage worth useful legal winner thank year wave sausage worth title";
const NET: Network = Network::Devnet;

/// A chain and mempool held in memory and served honestly, or with one filter altered.
struct Mock {
    name: &'static str,
    blocks: RefCell<Vec<Block>>,
    mempool: RefCell<Vec<(u64, Vec<Transaction>)>>,
    alerts: RefCell<Vec<DsProofAlert>>,
    /// Height whose filter is served without its first element.
    omit_at: Option<u64>,
    /// Requests served, for checking what the wallet asked for.
    log: RefCell<Vec<String>>,
}

impl Mock {
    fn new(name: &'static str, blocks: Vec<Block>) -> Self {
        Self {
            name,
            blocks: RefCell::new(blocks),
            mempool: RefCell::new(Vec::new()),
            alerts: RefCell::new(Vec::new()),
            omit_at: None,
            log: RefCell::new(Vec::new()),
        }
    }

    fn filter(&self, height: u64) -> Vec<u8> {
        let block = &self.blocks.borrow()[height as usize];
        if self.omit_at == Some(height) {
            let elements = block_filter_elements(block);
            build_filter(&block.header.block_hash(), &elements[1..])
        } else {
            block_filter(block)
        }
    }

    fn filter_headers(&self) -> Vec<Hash32> {
        let mut prev = GENESIS_PREV_FILTER_HEADER;
        (0..self.blocks.borrow().len() as u64)
            .map(|h| {
                prev = filter_header(&filter_hash(&self.filter(h)), &prev);
                prev
            })
            .collect()
    }

    fn tip(&self) -> u64 {
        self.blocks.borrow().len() as u64 - 1
    }

    /// Batches up to 2 transactions are sent in full, larger ones as filters.
    fn batch(&self, id: u64, txs: &[Transaction]) -> MempoolBatch {
        let body = if txs.len() <= 2 {
            BatchBody::Full(txs.iter().map(Transaction::to_bytes).collect())
        } else {
            let elements: Vec<Hash32> = txs
                .iter()
                .flat_map(|t| t.outputs.iter().map(|o| o.addr_hash))
                .collect();
            BatchBody::Filter {
                tx_count: txs.len() as u64,
                filter: build_filter(&mempool_filter_key(id), &elements),
            }
        };
        MempoolBatch { batch_id: id, body }
    }

    fn serve(&self, path: &str) -> Option<Vec<u8>> {
        let parts: Vec<&str> = path.trim_start_matches("/v1/").split('/').collect();
        let num = |i: usize| parts.get(i).and_then(|p| p.parse::<u64>().ok());
        let blocks = self.blocks.borrow();
        let tip = self.tip();
        match parts[0] {
            "status" => Some(
                Status {
                    genesis_hash: NET.genesis_hash(),
                    tip: Tip {
                        height: tip,
                        block_hash: blocks[tip as usize].header.block_hash(),
                        filter_header: self.filter_headers()[tip as usize],
                    },
                    fees: Fees {
                        minimum: 1,
                        normal: 1,
                        priority: 1,
                    },
                }
                .to_bytes(),
            ),
            "headers" | "filters" => {
                let i = num(1)?;
                if i >= published_bundles(tip) {
                    return None;
                }
                let range = (i * BUNDLE_SIZE)..((i + 1) * BUNDLE_SIZE);
                Some(if parts[0] == "headers" {
                    range
                        .flat_map(|h| blocks[h as usize].header.to_bytes())
                        .collect()
                } else {
                    let filters: Vec<Vec<u8>> = range.map(|h| self.filter(h)).collect();
                    encode_filter_bundle(i, &filters)
                })
            }
            "page" => {
                let p = num(1)?;
                let start = p * PAGE_SIZE;
                if start > tip {
                    return None;
                }
                let end = (start + PAGE_SIZE - 1).min(tip);
                Some(
                    Page {
                        index: p,
                        entries: (start..=end)
                            .map(|h| BlockEntry {
                                header: blocks[h as usize].header.clone(),
                                filter: self.filter(h),
                            })
                            .collect(),
                    }
                    .to_bytes(),
                )
            }
            "checkpoints" => {
                let fh = self.filter_headers();
                let cps: Vec<Hash32> = fh
                    .iter()
                    .skip(BUNDLE_SIZE as usize - 1)
                    .step_by(BUNDLE_SIZE as usize)
                    .copied()
                    .collect();
                Some(encode_checkpoints(&cps))
            }
            "filter-header" => {
                let h = num(1)? as usize;
                let b = blocks.get(h)?;
                Some(encode_filter_header(
                    &b.header.block_hash(),
                    &self.filter_headers()[h],
                ))
            }
            "block" => blocks
                .iter()
                .find(|b| hex::encode(b.header.block_hash()) == parts[1])
                .map(Block::to_bytes),
            "dsproofs" => Some(encode_alerts(&self.alerts.borrow())),
            "mempool" => {
                let pool = self.mempool.borrow();
                match num(1) {
                    None => {
                        let batches: Vec<_> =
                            pool.iter().map(|(id, txs)| self.batch(*id, txs)).collect();
                        Some(encode_mempool(&batches))
                    }
                    Some(id) => pool.iter().find(|(i, _)| *i == id).map(|(_, txs)| {
                        encode_tx_list(&txs.iter().map(Transaction::to_bytes).collect::<Vec<_>>())
                    }),
                }
            }
            _ => None,
        }
    }
}

impl Server for Mock {
    fn label(&self) -> String {
        self.name.to_string()
    }

    async fn get(&self, path: &str) -> Result<Vec<u8>, Error> {
        self.log.borrow_mut().push(path.to_string());
        self.serve(path)
            .ok_or_else(|| Error::new(format!("{}{path}: 404", self.name)))
    }

    async fn post(&self, path: &str, body: &[u8]) -> Result<Vec<u8>, Error> {
        assert_eq!(path, "/v1/tx");
        Ok(Transaction::from_bytes(body)
            .map_err(Error::new)?
            .txid()
            .to_vec())
    }
}

/// Append a block with a coinbase to `reward_to` and the given transactions.
fn push_block(chain: &mut Vec<Block>, reward_to: Hash32, txs: Vec<Transaction>) {
    push_block_after(chain, reward_to, txs, 300);
}

/// Append a block `spacing` seconds after the last, with the difficulty that follows from it.
fn push_block_after(
    chain: &mut Vec<Block>,
    reward_to: Hash32,
    txs: Vec<Transaction>,
    spacing: u64,
) {
    let height = chain.len() as u64;
    let prev = chain.last().unwrap().header.clone();
    let headers: Vec<BlockHeader> = chain[chain.len().saturating_sub(61)..]
        .iter()
        .map(|b| b.header.clone())
        .collect();
    let mut all = vec![Transaction {
        coinbase_height: Some(height),
        inputs: vec![],
        outputs: vec![Output {
            addr_version: 1,
            addr_hash: reward_to,
            amount: BLOCK_REWARD,
        }],
        auth: vec![],
    }];
    all.extend(txs);
    chain.push(Block {
        header: BlockHeader {
            version: 1,
            prev_hash: prev.block_hash(),
            merkle_root: Block::compute_merkle_root(&all),
            timestamp: prev.timestamp + spacing,
            target_bits: next_target_bits(NET, &headers),
            nonce: height,
        },
        transactions: all,
    });
}

fn opts() -> SyncOptions {
    SyncOptions {
        now: 4_000_000_000,
        decoys_per_match: 1,
        checkpoints: Vec::new(),
        keep_blocks: KEEP_BLOCKS,
        spare_keys: 0,
    }
}

fn run<S: Server>(
    state: &mut WalletState,
    seed: &MasterSeed,
    servers: &[S],
) -> Result<SyncReport, Error> {
    run_with(state, seed, servers, &opts())
}

fn run_with<S: Server>(
    state: &mut WalletState,
    seed: &MasterSeed,
    servers: &[S],
    opts: &SyncOptions,
) -> Result<SyncReport, Error> {
    let mut rng = ChaCha20Rng::from_seed([5u8; 32]);
    pollster::block_on(sync(state, Some(seed), servers, opts, &mut rng, |_, _| {}))
}

const STRANGER: Hash32 = [0x55; 32];

#[test]
fn restore_finds_payments_past_the_first_gap_window() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let addr = |i| seed.key_at(i).address_hash();
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, addr(0), vec![]);
    push_block(&mut chain, STRANGER, vec![]);
    push_block(&mut chain, addr(38), vec![]); // last receive address of the first window
    push_block(&mut chain, addr(60), vec![]); // only found once the window grows
    for _ in 0..3 {
        push_block(&mut chain, STRANGER, vec![]);
    }
    let server = Mock::new("honest", chain);

    let mut state = WalletState::new(NET);
    let report = run(&mut state, &seed, &[server]).unwrap();
    assert_eq!(report.matched_blocks, 3);
    assert_eq!(state.balance().unwrap().spendable, 3 * BLOCK_REWARD);
    assert!(state.keys.len() > 60);
    assert_eq!(report.agreed, ["honest"]);
}

#[test]
fn a_server_that_omits_an_address_is_caught() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, seed.key_at(0).address_hash(), vec![]);
    push_block(&mut chain, STRANGER, vec![]);
    let honest = Mock::new("honest", chain.clone());
    let mut liar = Mock::new("liar", chain);
    liar.omit_at = Some(1);
    // The wallet takes headers and filters from the last of the highest servers: the honest one.
    // It finds the block where the liar's filters part from its own, checks it, and drops the
    // liar.
    let mut state = WalletState::new(NET);
    let report = run(&mut state, &seed, &[liar, honest]).unwrap();
    assert!(
        report.warnings.iter().any(|w| w.contains("liar")),
        "{:?}",
        report.warnings
    );
    assert_eq!(report.agreed, ["honest"]);
    assert_eq!(
        state.balance().unwrap().spendable + state.balance().unwrap().immature,
        BLOCK_REWARD
    );
}

#[test]
fn servers_can_be_checked_before_they_are_used() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, seed.key_at(0).address_hash(), vec![]);
    push_quiet(&mut chain, 20);
    let check =
        |state: &WalletState, server: &Mock| pollster::block_on(check_server(state, server));
    let good = Mock::new("good", chain.clone());

    // Nothing to compare with before the first sync.
    let mut state = WalletState::new(NET);
    let found = check(&state, &good).unwrap();
    assert_eq!((found.tip_height, found.agrees), (21, None));

    run(&mut state, &seed, &[Mock::new("honest", chain.clone())]).unwrap();
    assert_eq!(check(&state, &good).unwrap().agrees, Some(true));
    let mut liar = Mock::new("liar", chain.clone());
    liar.omit_at = Some(1);
    assert_eq!(check(&state, &liar).unwrap().agrees, Some(false));
    // Being a few blocks behind is no reason to distrust it.
    chain.truncate(15);
    let behind = check(&state, &Mock::new("behind", chain)).unwrap();
    assert_eq!((behind.tip_height, behind.agrees), (14, Some(true)));
}

#[test]
fn a_rescan_finds_the_same_payments_again() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, seed.key_at(0).address_hash(), vec![]);
    push_block(&mut chain, seed.key_at(30).address_hash(), vec![]);
    push_quiet(&mut chain, 5);
    let mined = chain[1].header.timestamp;
    let servers = [Mock::new("one", chain.clone()), Mock::new("two", chain)];
    let mut state = WalletState::new(NET);
    assert_eq!(run(&mut state, &seed, &servers).unwrap().agreed.len(), 2);
    let before = state.balance().unwrap();
    assert_eq!(state.history()[0].time, Some(mined));
    // Nothing new, and both still agree.
    assert_eq!(run(&mut state, &seed, &servers).unwrap().agreed.len(), 2);

    let keys = state.keys.len();
    state.rescan();
    assert_eq!((state.txs.len(), state.tip_height()), (0, None));
    // It already has its addresses, so it doesn't need its seed.
    let mut rng = ChaCha20Rng::from_seed([5; 32]);
    let opts = opts();
    let synced = sync(&mut state, None, &servers, &opts, &mut rng, |_, _| {});
    assert!(!pollster::block_on(synced).unwrap().needs_seed);
    assert_eq!((state.balance().unwrap(), state.keys.len()), (before, keys));
}

#[test]
fn a_lying_primary_is_caught_too() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, seed.key_at(0).address_hash(), vec![]);
    push_block(&mut chain, STRANGER, vec![]);
    let honest = Mock::new("honest", chain.clone());
    let mut liar = Mock::new("liar", chain);
    liar.omit_at = Some(1);
    // The wallet takes headers and filters from the last of the highest servers: the liar.
    let mut state = WalletState::new(NET);
    let err = run(&mut state, &seed, &[honest, liar]).unwrap_err();
    assert!(err.0.starts_with("liar's filter for block 1"), "{err}");
}

#[test]
fn reorgs_replace_transactions_from_the_old_branch() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mine = seed.key_at(0).address_hash();
    let mut chain = vec![NET.genesis_block()];
    for _ in 0..3 {
        push_block(&mut chain, STRANGER, vec![]);
    }
    let mut old_branch = chain.clone();
    push_block(&mut old_branch, mine, vec![]);
    push_block(&mut old_branch, mine, vec![]);
    let server = Mock::new("honest", old_branch);
    let mut state = WalletState::new(NET);
    run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    assert_eq!(state.history().len(), 2);

    // The other branch pays the wallet once, and is longer.
    let mut new_branch = chain;
    push_block(&mut new_branch, STRANGER, vec![]);
    push_block(&mut new_branch, mine, vec![]);
    push_block(&mut new_branch, STRANGER, vec![]);
    *server.blocks.borrow_mut() = new_branch;
    let report = run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    assert_eq!(report.reorged_blocks, 2);
    assert_eq!(state.history().len(), 1);
    assert_eq!(state.history()[0].height, Some(5));
}

#[test]
fn payments_spend_change_and_settle() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, seed.key_at(0).address_hash(), vec![]);
    for _ in 0..NET.coinbase_maturity() {
        push_block(&mut chain, STRANGER, vec![]);
    }
    let server = Mock::new("honest", chain.clone());
    let mut state = WalletState::new(NET);
    run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    assert_eq!(state.balance().unwrap().spendable, BLOCK_REWARD);

    let to = Address {
        network: Some(NET),
        version: 1,
        hash: STRANGER,
    };
    let mut rng = ChaCha20Rng::from_seed([9u8; 32]);
    let pay = build_payment(&state, &seed, &to, Amount::Exact(30_000_000), 2, &mut rng).unwrap();
    let size = pay.tx.to_bytes().len() as u64;
    // At least the fee rate, overpaying by at most a few bytes of varint slack.
    assert!(
        pay.fee >= 2 * size && pay.fee <= 2 * (size + 8),
        "fee {} for {size} bytes",
        pay.fee
    );
    assert_eq!(pay.amount + pay.fee + pay.change, BLOCK_REWARD);
    state.pending.push(electuary_client::state::PendingTx {
        raw: pay.tx.to_bytes(),
        sent_at: 0,
    });
    let b = state.balance().unwrap();
    assert_eq!(
        (b.spendable, b.outgoing, b.incoming),
        (0, BLOCK_REWARD, pay.change)
    );
    assert!(build_payment(&state, &seed, &to, Amount::Exact(10_000), 1, &mut rng).is_err());

    // Once mined, the change is spendable and nothing is pending.
    push_block(&mut chain, STRANGER, vec![pay.tx.clone()]);
    *server.blocks.borrow_mut() = chain;
    run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    assert!(state.pending.is_empty());
    assert_eq!(state.balance().unwrap().spendable, pay.change);
    assert_eq!(state.next_unused(1), 3, "change went to index 1");
    let all = build_payment(&state, &seed, &to, Amount::All, 1, &mut rng).unwrap();
    assert_eq!((all.change, all.amount + all.fee), (0, pay.change));
}

#[test]
fn long_chains_sync_from_bundles_then_pages() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mine = seed.key_at(0).address_hash();
    let mut chain = vec![NET.genesis_block()];
    for h in 1..1_150u64 {
        let to = if h == 500 || h == 1_120 {
            mine
        } else {
            STRANGER
        };
        push_block(&mut chain, to, vec![]);
    }
    let server = Mock::new("honest", chain.clone());
    let mut state = WalletState::new(NET);
    let report = run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    assert_eq!(report.tip_height, 1_149);
    assert_eq!(report.matched_blocks, 2);
    assert_eq!(state.history().len(), 2);
    let gets: Vec<String> = server
        .log
        .borrow()
        .iter()
        .filter(|p| !p.starts_with("/v1/block/"))
        .cloned()
        .collect();
    assert_eq!(
        gets,
        [
            "/v1/status",
            "/v1/headers/0",
            "/v1/filters/0",
            "/v1/page/10",
            "/v1/page/11",
            "/v1/mempool",
            "/v1/dsproofs"
        ]
    );

    // The next sync starts 100 blocks back, from pages, and only scans what's new.
    server.log.borrow_mut().clear();
    push_block(&mut chain, mine, vec![]);
    *server.blocks.borrow_mut() = chain;
    let report = run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    assert_eq!((report.tip_height, report.matched_blocks), (1_150, 1));
    assert_eq!(state.history().len(), 3);
    assert!(server.log.borrow().contains(&"/v1/page/10".to_string()));
    assert!(!server
        .log
        .borrow()
        .iter()
        .any(|p| p.starts_with("/v1/headers/") || p.starts_with("/v1/filters/")));
}

#[test]
fn a_lying_server_is_caught_through_a_checkpoint() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, seed.key_at(0).address_hash(), vec![]);
    for _ in 2..1_100 {
        push_block(&mut chain, STRANGER, vec![]);
    }
    let honest = Mock::new("honest", chain.clone());
    let mut liar = Mock::new("liar", chain);
    liar.omit_at = Some(1);
    let mut state = WalletState::new(NET);
    let report = run(&mut state, &seed, &[liar, honest]).unwrap();
    assert!(report.warnings.iter().any(|w| w.starts_with("liar serves")));
    assert_eq!(state.history().len(), 1);
}

#[test]
fn a_chain_with_the_wrong_difficulty_is_rejected() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    for _ in 0..5 {
        push_block(&mut chain, STRANGER, vec![]);
    }
    // Make block 3 easier than the rules allow (devnet's floor is the easiest target, so go
    // harder instead) and relink the blocks after it.
    chain[3].header.target_bits = 0x1f00_ffff;
    for h in 4..chain.len() {
        chain[h].header.prev_hash = chain[h - 1].header.block_hash();
    }
    let server = Mock::new("faker", chain);
    let mut state = WalletState::new(NET);
    let err = run(&mut state, &seed, &[server]).unwrap_err();
    assert!(err.0.contains("wrong difficulty"), "{err}");
}

#[test]
fn unconfirmed_payments_show_as_incoming() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mine = seed.key_at(0).address_hash();
    let mut chain = vec![NET.genesis_block()];
    for _ in 0..3 {
        push_block(&mut chain, STRANGER, vec![]);
    }
    let pay = |to: Hash32, amount: u64, nonce: u64| Transaction {
        // A coinbase-shaped stand-in: the wallet only reads the outputs.
        coinbase_height: Some(1_000_000 + nonce),
        inputs: vec![],
        outputs: vec![Output {
            addr_version: 1,
            addr_hash: to,
            amount,
        }],
        auth: vec![],
    };
    let server = Mock::new("honest", chain);
    // One small batch sent in full, and one large batch sent as a filter.
    server
        .mempool
        .borrow_mut()
        .push((10, vec![pay(mine, 7_000, 1)]));
    server.mempool.borrow_mut().push((
        11,
        vec![
            pay(STRANGER, 1, 2),
            pay(seed.key_at(2).address_hash(), 9_000, 3),
            pay(STRANGER, 1, 4),
        ],
    ));
    let mut state = WalletState::new(NET);
    let report = run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    assert_eq!(report.unconfirmed_txs, 2);
    assert_eq!(state.balance().unwrap().incoming, 16_000);
    assert!(server.log.borrow().contains(&"/v1/mempool/11".to_string()));
    assert_eq!(
        state.next_unused(0),
        4,
        "unconfirmed payments use up addresses"
    );

    // Once the batches leave the mempool, so do the payments.
    server.mempool.borrow_mut().clear();
    run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    assert_eq!(state.balance().unwrap().incoming, 0);
}

#[test]
fn the_chain_with_more_work_wins_over_the_longer_one() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mine = seed.key_at(0).address_hash();
    let mut chain = vec![NET.genesis_block()];
    // Fast blocks raise the difficulty. On one branch they carry on; on the other they slow right
    // down, so the difficulty falls fast and eight blocks there weigh less than five here.
    for _ in 0..70 {
        push_block_after(&mut chain, STRANGER, vec![], 1);
    }
    let mut heavy = chain.clone();
    push_block_after(&mut heavy, mine, vec![], 1);
    for _ in 0..4 {
        push_block_after(&mut heavy, STRANGER, vec![], 1);
    }
    let mut long = chain;
    for _ in 0..8 {
        push_block_after(&mut long, STRANGER, vec![], 1_800);
    }
    let heavy = Mock::new("heavy", heavy);
    let long = Mock::new("long", long);
    let mut state = WalletState::new(NET);
    let report = run(&mut state, &seed, &[heavy, long]).unwrap();
    assert_eq!(report.tip_height, 75);
    assert_eq!(report.reorged_blocks, 0);
    assert_eq!(
        state.history().len(),
        1,
        "found the payment on the heavier chain"
    );
    assert!(report
        .warnings
        .iter()
        .any(|w| w.starts_with("following heavy")));
}

#[test]
fn double_spend_alerts_on_the_wallets_coins_are_shown() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, seed.key_at(0).address_hash(), vec![]);
    push_block(&mut chain, STRANGER, vec![]);
    let server = Mock::new("honest", chain);
    let alert = |height| DsProofAlert {
        outpoint: electuary_xsl::types::OutPoint {
            height,
            tx_index: 0,
            out_index: 0,
        },
        original_txid: [1; 32],
        conflicting_txid: [2; 32],
    };
    // Block 2's coinbase isn't the wallet's, so only the first alert concerns it.
    *server.alerts.borrow_mut() = vec![alert(1), alert(2)];
    let mut state = WalletState::new(NET);
    let report = run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    let found: Vec<&String> = report
        .warnings
        .iter()
        .filter(|w| w.starts_with("double-spend attempt"))
        .collect();
    assert_eq!(found.len(), 1, "{:?}", report.warnings);
    assert!(found[0].ends_with("spend coin 1:0:0; don't count on either until one confirms"));
}

#[test]
fn fee_bumps_keep_the_payment_and_pay_more() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, seed.key_at(0).address_hash(), vec![]);
    for _ in 0..NET.coinbase_maturity() {
        push_block(&mut chain, STRANGER, vec![]);
    }
    let server = Mock::new("honest", chain);
    let mut state = WalletState::new(NET);
    run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    let to = Address {
        network: Some(NET),
        version: 1,
        hash: STRANGER,
    };
    let mut rng = ChaCha20Rng::from_seed([4u8; 32]);
    let pay = build_payment(&state, &seed, &to, Amount::Exact(30_000_000), 1, &mut rng).unwrap();
    state.pending.push(electuary_client::state::PendingTx {
        raw: pay.tx.to_bytes(),
        sent_at: 0,
    });

    // Amounts and fees too large to add up are refused, not wrapped around to small ones.
    for (amount, rate) in [(u64::MAX - 200, 1), (30_000_000, u64::MAX / 2)] {
        assert!(build_payment(&state, &seed, &to, Amount::Exact(amount), rate, &mut rng).is_err());
    }
    assert!(
        electuary_client::build_bump(&state, &seed, &pay.tx.txid(), u64::MAX / 2, &mut rng)
            .is_err()
    );

    // History shows who was paid and what it cost, without the change.
    let (mined, sent) = (&state.history()[0], &state.history()[1]);
    assert_eq!((mined.fee, mined.paid[0].amount), (None, BLOCK_REWARD));
    assert_eq!((sent.fee, sent.paid.len()), (Some(pay.fee), 1));
    assert_eq!(sent.paid[0].addr_hash, STRANGER);
    assert_eq!(sent.net, -30_000_000 - i128::from(pay.fee));

    let fb = electuary_client::build_bump(&state, &seed, &pay.tx.txid(), 4, &mut rng).unwrap();
    let new = &fb.bump.tx;
    let size = new.to_bytes().len() as u64;
    assert!(
        fb.fee > fb.old_fee && fb.fee >= 4 * size,
        "{} for {size} bytes",
        fb.fee
    );
    assert_eq!(fb.added_coins, 0);
    assert_eq!(new.inputs, pay.tx.inputs);
    assert!(new
        .outputs
        .iter()
        .any(|o| o.addr_hash == STRANGER && o.amount == 30_000_000));
    assert_eq!(
        fb.bump.shrink_proofs.len(),
        1,
        "the change shrank, so it needs a proof"
    );
    let decoded = electuary_xsl::types::TxBump::from_bytes(&fb.bump.to_bytes()).unwrap();
    assert_eq!(decoded, fb.bump);

    // Once replaced, the bump is what's pending, and the old one can't be bumped again.
    state.replace_pending(&pay.tx.txid(), new.to_bytes(), 1);
    assert_eq!(state.pending.len(), 1);
    assert!(electuary_client::build_bump(&state, &seed, &pay.tx.txid(), 8, &mut rng).is_err());
    assert_eq!(
        state.balance().unwrap().incoming,
        BLOCK_REWARD - 30_000_000 - fb.fee
    );
}

/// Checkpoints at 999, 1999, ... taken from `server`'s chain.
fn checkpoints_of(server: &Mock) -> Vec<Checkpoint> {
    let fh = server.filter_headers();
    (1..=server.tip() / BUNDLE_SIZE)
        .map(|n| n * BUNDLE_SIZE - 1)
        .map(|h| Checkpoint {
            height: h,
            block_hash: server.blocks.borrow()[h as usize].header.block_hash(),
            filter_header: fh[h as usize],
        })
        .collect()
}

#[test]
fn a_wallet_with_a_birthday_starts_at_a_checkpoint() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mine = seed.key_at(0).address_hash();
    let mut chain = vec![NET.genesis_block()];
    for h in 1..2_150u64 {
        push_block(&mut chain, if h == 2_120 { mine } else { STRANGER }, vec![]);
    }
    let server = Mock::new("honest", chain.clone());
    let opts = SyncOptions {
        checkpoints: checkpoints_of(&server),
        ..opts()
    };
    let mut state = WalletState {
        birthday: Some(2_100),
        ..WalletState::new(NET)
    };
    let report = run_with(&mut state, &seed, std::slice::from_ref(&server), &opts).unwrap();
    assert_eq!(report.tip_height, 2_149);
    // It starts after 1999 or, stepping back at random, after 999; never at genesis here.
    let base = state.base();
    assert!(base == 2_000 || base == 1_000, "started at {base}");
    assert_eq!(state.tip_height(), Some(2_149));
    assert_eq!(state.history().len(), 1);
    assert_eq!(state.balance().unwrap().spendable, BLOCK_REWARD);
    let log = server.log.borrow().clone();
    assert!(!log.contains(&"/v1/headers/0".to_string()), "{log:?}");

    // Later syncs carry on from there, reorgs and all.
    server.log.borrow_mut().clear();
    chain.pop();
    push_block(&mut chain, mine, vec![]);
    push_block(&mut chain, mine, vec![]);
    *server.blocks.borrow_mut() = chain;
    let report = run_with(&mut state, &seed, std::slice::from_ref(&server), &opts).unwrap();
    assert_eq!((report.tip_height, report.reorged_blocks), (2_150, 1));
    assert_eq!(state.base(), base);
    assert_eq!(state.history().len(), 3);

    // A wallet with no birthday still starts at genesis and passes through the checkpoints.
    let mut fresh = WalletState::new(NET);
    run_with(&mut fresh, &seed, std::slice::from_ref(&server), &opts).unwrap();
    assert_eq!(fresh.base(), 0);
    assert_eq!(fresh.history().len(), 3);
}

#[test]
fn a_chain_that_misses_a_checkpoint_is_rejected() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    for _ in 1..1_010 {
        push_block(&mut chain, STRANGER, vec![]);
    }
    let server = Mock::new("other", chain);
    let mut checkpoints = checkpoints_of(&server);
    checkpoints[0].block_hash[0] ^= 1;
    let opts = SyncOptions {
        checkpoints,
        ..opts()
    };
    for birthday in [None, Some(1_005)] {
        let mut state = WalletState {
            birthday,
            ..WalletState::new(NET)
        };
        let err = run_with(&mut state, &seed, std::slice::from_ref(&server), &opts).unwrap_err();
        assert!(err.0.contains("checkpoint"), "{err}");
        assert!(state.block_hashes.is_empty() && state.anchor.is_none());
    }
}

#[test]
fn the_starting_checkpoint_steps_back_at_random() {
    use electuary_client::checkpoints::starting_checkpoint;
    let cps: Vec<Checkpoint> = (1..=5u64)
        .map(|n| Checkpoint {
            height: n * 1_000 - 1,
            block_hash: [0; 32],
            filter_header: [0; 32],
        })
        .collect();
    let mut rng = ChaCha20Rng::from_seed([7u8; 32]);
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..200 {
        let h = starting_checkpoint(&cps, 3_500, 10_000, &mut rng).map(|c| c.height);
        seen.insert(h);
    }
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        [Some(999), Some(1_999), Some(2_999)]
    );
    // Never past the tip, and genesis once there's nothing below the birthday.
    assert_eq!(
        starting_checkpoint(&cps, 3_500, 1_500, &mut rng)
            .map(|c| c.height)
            .unwrap_or(999),
        999
    );
    assert_eq!(starting_checkpoint(&cps, 500, 10_000, &mut rng), None);
}

/// Mine a block whose reward goes to a vault address (address version 2).
fn push_vault_block(chain: &mut Vec<Block>, to: Hash32) {
    push_block(chain, to, vec![]);
    let block = chain.last_mut().unwrap();
    block.transactions[0].outputs[0].addr_version = 2;
    block.header.merkle_root = Block::compute_merkle_root(&block.transactions);
}

/// A vault of `seed` and another cosigner, with 100 addresses.
fn two_of_two(seed: &MasterSeed) -> Vault {
    // Real keys throughout: importing checks every one, as Scruple does.
    let ours = seed.vault_pool(0, 100, &|_| {});
    let theirs = MasterSeed::from_bytes([0x5a; 64]).vault_pool(0, 100, &|_| {});
    Vault::new(
        "Savings".into(),
        2,
        0,
        vec![
            Cosigner {
                role: CosignerRole::Desktop,
                label: "pc".into(),
                pool: ours,
                reserve: vec![],
            },
            Cosigner {
                role: CosignerRole::Phone,
                label: "phone".into(),
                pool: theirs,
                reserve: vec![],
            },
        ],
    )
    .unwrap()
}

#[test]
fn imported_vaults_find_their_payments_and_keep_their_own_balance() {
    use electuary_client::vault::{add_vault, backup_json, parse_vault};
    use electuary_client::Account;

    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let vault = two_of_two(&seed);

    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, seed.key_at(0).address_hash(), vec![]);
    push_vault_block(&mut chain, vault.addr_hash_at(0));
    push_vault_block(&mut chain, vault.addr_hash_at(30));
    push_vault_block(&mut chain, vault.addr_hash_at(64)); // past the first gap window
    push_block(&mut chain, STRANGER, vec![]);
    let server = Mock::new("honest", chain.clone());

    // The wallet syncs first, then the vault is added and found in blocks it already holds.
    let mut state = WalletState::new(NET);
    run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    let text = backup_json(&vault, NET, 0);
    let v = add_vault(&mut state, parse_vault(&text, NET).unwrap(), &seed).unwrap();
    assert!(add_vault(&mut state, vault.clone(), &seed).is_err());
    let me = state.vaults[v].me.expect("the wallet is a cosigner");
    assert_eq!(state.vaults[v].vault.cosigners[me].label, "pc");
    let report = run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    assert_eq!(report.new_txs, 3);
    let account = Account::Vault(v);
    assert_eq!(
        state.balance_in(account).unwrap().spendable,
        3 * BLOCK_REWARD
    );
    assert_eq!(state.balance().unwrap().spendable, BLOCK_REWARD);
    assert_eq!(state.history_in(account).len(), 3);
    assert_eq!(state.history().len(), 1);
    assert_eq!(state.next_unused_in(account, 0), Some(2));

    // New payments to the vault are found on later syncs, and its state survives saving.
    push_vault_block(&mut chain, vault.addr_hash_at(66));
    for _ in 0..NET.coinbase_maturity() {
        push_block(&mut chain, STRANGER, vec![]);
    }
    *server.blocks.borrow_mut() = chain;
    let mut state: WalletState =
        serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
    run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    assert_eq!(
        state.balance_in(account).unwrap().spendable,
        4 * BLOCK_REWARD
    );
}

/// Serves a [`Mock`], but answers each request only after the wallet has had the chance to send
/// more, and later requests sooner, so answers arrive out of order.
struct Slow {
    inner: Mock,
    open: Cell<usize>,
    most_open: Cell<usize>,
}

impl Server for Slow {
    fn label(&self) -> String {
        self.inner.label()
    }

    async fn get(&self, path: &str) -> Result<Vec<u8>, Error> {
        self.open.set(self.open.get() + 1);
        self.most_open
            .set(self.most_open.get().max(self.open.get()));
        let answer = self.inner.get(path).await;
        let mut waits = 20 - self.open.get().min(19);
        std::future::poll_fn(|cx| {
            if waits == 0 {
                return Poll::Ready(());
            }
            waits -= 1;
            cx.waker().wake_by_ref();
            Poll::Pending
        })
        .await;
        self.open.set(self.open.get() - 1);
        answer
    }

    async fn post(&self, path: &str, body: &[u8]) -> Result<Vec<u8>, Error> {
        self.inner.post(path, body).await
    }
}

#[test]
fn downloads_overlap_without_changing_the_result() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mine = seed.key_at(0).address_hash();
    let mut chain = vec![NET.genesis_block()];
    for h in 1..1_350u64 {
        let to = if h % 60 == 0 { mine } else { STRANGER };
        push_block(&mut chain, to, vec![]);
    }
    let mut one_by_one = WalletState::new(NET);
    let expected = run(
        &mut one_by_one,
        &seed,
        &[Mock::new("honest", chain.clone())],
    )
    .unwrap();

    let slow = Slow {
        inner: Mock::new("slow", chain),
        open: Cell::new(0),
        most_open: Cell::new(0),
    };
    let mut state = WalletState::new(NET);
    let report = run(&mut state, &seed, std::slice::from_ref(&slow)).unwrap();
    assert_eq!(slow.most_open.get(), MAX_REQUESTS);
    assert_eq!(slow.open.get(), 0);
    assert_eq!(report.new_txs, 22);
    assert_eq!(
        (report.matched_blocks, report.decoy_blocks, report.new_txs),
        (
            expected.matched_blocks,
            expected.decoy_blocks,
            expected.new_txs
        )
    );
    assert_eq!(
        serde_json::to_string(&state).unwrap(),
        serde_json::to_string(&one_by_one).unwrap()
    );
    // Slices of the chain are still asked for in height order, like every other wallet's.
    let log = slow.inner.log.borrow();
    let slices: Vec<&str> = log
        .iter()
        .map(String::as_str)
        .filter(|p| {
            ["/v1/headers", "/v1/filters", "/v1/page"]
                .iter()
                .any(|s| p.starts_with(s))
        })
        .collect();
    assert_eq!(
        slices,
        [
            "/v1/headers/0",
            "/v1/filters/0",
            "/v1/page/10",
            "/v1/page/11",
            "/v1/page/12",
            "/v1/page/13"
        ]
    );
}

#[test]
fn a_sync_cut_off_anywhere_loses_nothing() {
    use electuary_client::vault::add_vault;
    use electuary_client::Account;
    use std::future::Future;
    use std::task::{Context, Waker};

    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let key = |i| seed.key_at(i).address_hash();
    let vault = two_of_two(&seed);
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, key(0), vec![]);
    push_vault_block(&mut chain, vault.addr_hash_at(0));
    let mut start = WalletState::new(NET);
    add_vault(&mut start, vault.clone(), &seed).unwrap();
    run(&mut start, &seed, &[Mock::new("honest", chain.clone())]).unwrap();

    // While the wallet is away, payments arrive that are only found by widening the search,
    // some of them in blocks before the payment that widens it.
    push_block(&mut chain, key(42), vec![]);
    push_vault_block(&mut chain, vault.addr_hash_at(60));
    push_block(&mut chain, STRANGER, vec![]);
    push_block(&mut chain, key(4), vec![]);
    push_vault_block(&mut chain, vault.addr_hash_at(30));
    for _ in 0..10 {
        push_block(&mut chain, STRANGER, vec![]);
    }
    let slow = || Slow {
        inner: Mock::new("slow", chain.clone()),
        open: Cell::new(0),
        most_open: Cell::new(0),
    };
    let balances = |s: &WalletState| {
        let v = s.balance_in(Account::Vault(0)).unwrap();
        let w = s.balance().unwrap();
        (w.spendable + w.immature, v.spendable + v.immature)
    };

    let mut finished = false;
    let mut resumed_downloads = 0;
    for polls in (1..).step_by(31) {
        let mut state = start.clone();
        {
            let server = slow();
            let (opts, mut rng) = (opts(), ChaCha20Rng::from_seed([polls as u8; 32]));
            let servers = std::slice::from_ref(&server);
            let mut sync = std::pin::pin!(sync(
                &mut state,
                Some(&seed),
                servers,
                &opts,
                &mut rng,
                |_, _| {}
            ));
            let mut cx = Context::from_waker(Waker::noop());
            finished = (0..polls).any(|_| sync.as_mut().poll(&mut cx).is_ready());
        }
        // What an app would do: save the wallet as it is, load it later, and sync again.
        let saved = serde_json::to_string(&state).unwrap();
        let mut state: WalletState = serde_json::from_str(&saved).unwrap();
        let left: Vec<String> = state
            .downloads
            .iter()
            .map(|(h, _)| format!("/v1/block/{}", hex::encode(state.hash_at(*h).unwrap())))
            .collect();
        let server = slow();
        run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
        let what = format!("cut off after {polls} polls");
        assert_eq!(state.txs.len(), 6, "{what}");
        assert_eq!(
            balances(&state),
            (3 * BLOCK_REWARD, 3 * BLOCK_REWARD),
            "{what}"
        );
        assert!(state.downloads.is_empty(), "{what}");
        // The blocks and decoys left over are asked for again, before anything new.
        let log = server.inner.log.borrow();
        let blocks: Vec<&String> = log.iter().filter(|p| p.starts_with("/v1/block/")).collect();
        assert!(blocks.len() >= left.len(), "{what}");
        assert!(
            blocks[..left.len()].iter().all(|b| left.contains(b)),
            "{what}"
        );
        resumed_downloads += left.len();
        if finished {
            break;
        }
    }
    assert!(finished && resumed_downloads > 0);
}

#[test]
fn a_bad_filter_is_not_kept() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mine = seed.key_at(0).address_hash();
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, STRANGER, vec![]);
    push_block(&mut chain, mine, vec![]);
    // Pay someone else in the same block, whose address comes first in the filter, so the liar
    // leaves out theirs and the wallet still downloads the block.
    let block = chain.last_mut().unwrap();
    let template = block.clone();
    *block = (0..=255u8)
        .map(|b| {
            let mut block = template.clone();
            block.transactions[0].outputs[0].amount -= 1_000_000;
            block.transactions[0].outputs.insert(
                0,
                Output {
                    addr_version: 1,
                    addr_hash: [b; 32],
                    amount: 1_000_000,
                },
            );
            block.transactions[0].outputs.sort();
            block.header.merkle_root = Block::compute_merkle_root(&block.transactions);
            block
        })
        .find(|b| block_filter_elements(b)[0] != mine)
        .unwrap();
    push_block(&mut chain, mine, vec![]);

    let mut liar = Mock::new("liar", chain.clone());
    liar.omit_at = Some(2);
    let mut state = WalletState::new(NET);
    let err = run(&mut state, &seed, &[liar]).unwrap_err();
    assert!(err.0.contains("lying"), "{err}");
    // An app that saves the wallet anyway isn't stuck with the liar's filter.
    assert_eq!(state.next_height(), 2);
    run(&mut state, &seed, &[Mock::new("honest", chain)]).unwrap();
    assert_eq!(state.txs.len(), 2);
}

/// Runs a vault through a normal sync, then one where a payment widens its address window and an
/// earlier new block pays an address that only the wider window covers.
#[test]
fn a_synced_vault_finds_payments_past_its_window() {
    use electuary_client::vault::add_vault;

    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let vault = two_of_two(&seed);
    let mut chain = vec![NET.genesis_block()];
    push_vault_block(&mut chain, vault.addr_hash_at(0));
    let mut state = WalletState::new(NET);
    add_vault(&mut state, vault.clone(), &seed).unwrap();
    run(&mut state, &seed, &[Mock::new("honest", chain.clone())]).unwrap();
    assert_eq!(state.txs.len(), 1);

    push_vault_block(&mut chain, vault.addr_hash_at(60));
    push_vault_block(&mut chain, vault.addr_hash_at(30));
    run(&mut state, &seed, &[Mock::new("honest", chain.clone())]).unwrap();
    assert_eq!(state.txs.len(), 3);

    // Version 0.2.0 missed the first of those. A wallet it saved finds it on the next sync.
    state.txs.retain(|t| t.height != 2);
    state.searched = None;
    run(&mut state, &seed, &[Mock::new("honest", chain)]).unwrap();
    assert_eq!(state.txs.len(), 3);
}

/// The heights of the blocks `server` was asked for, in order.
fn blocks_asked(server: &Mock) -> Vec<u64> {
    let blocks = server.blocks.borrow();
    let hashes: Vec<String> = blocks
        .iter()
        .map(|b| hex::encode(b.header.block_hash()))
        .collect();
    let log = server.log.borrow();
    log.iter()
        .filter_map(|p| p.strip_prefix("/v1/block/"))
        .map(|asked| hashes.iter().position(|h| h == asked).unwrap() as u64)
        .collect()
}

/// `n` blocks paying a stranger.
fn push_quiet(chain: &mut Vec<Block>, n: usize) {
    for _ in 0..n {
        push_block(chain, STRANGER, vec![]);
    }
}

#[test]
fn decoys_on_a_catch_up_come_from_the_blocks_it_covers() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    push_quiet(&mut chain, 420);
    let mut start = WalletState::new(NET);
    run(&mut start, &seed, &[Mock::new("honest", chain.clone())]).unwrap();
    push_quiet(&mut chain, 5);
    push_block(&mut chain, seed.key_at(0).address_hash(), vec![]);
    push_quiet(&mut chain, 5);

    for n in 0..20 {
        let server = Mock::new("honest", chain.clone());
        let mut state = start.clone();
        let mut rng = ChaCha20Rng::from_seed([n; 32]);
        let servers = std::slice::from_ref(&server);
        let opts = opts();
        let report = pollster::block_on(sync(
            &mut state,
            Some(&seed),
            servers,
            &opts,
            &mut rng,
            |_, _| {},
        ));
        assert_eq!(report.unwrap().decoy_blocks, 1);
        let asked = blocks_asked(&server);
        assert!(asked.contains(&426) && asked.len() == 2, "{asked:?}");
        // The server saw this sync ask for pages from block 300 on.
        assert!(asked.iter().all(|h| *h >= 300), "{asked:?}");
    }
}

#[test]
fn a_sync_with_nothing_new_asks_for_almost_nothing() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, seed.key_at(0).address_hash(), vec![]);
    push_quiet(&mut chain, 10);
    let servers = [Mock::new("one", chain.clone()), Mock::new("two", chain)];
    let mut state = WalletState::new(NET);
    run(&mut state, &seed, &servers).unwrap();
    for s in &servers {
        s.log.borrow_mut().clear();
    }
    let report = run(&mut state, &seed, &servers).unwrap();
    assert_eq!((report.tip_height, report.reorged_blocks), (11, 0));
    let mut asked: Vec<String> = servers.iter().flat_map(|s| s.log.take()).collect();
    asked.sort();
    assert_eq!(
        asked,
        ["/v1/dsproofs", "/v1/mempool", "/v1/status", "/v1/status"]
    );
}

#[test]
fn a_wallet_syncs_without_its_seed_and_catches_up_with_it() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let addr = |i| seed.key_at(i).address_hash();
    let mut chain = vec![NET.genesis_block()];
    push_quiet(&mut chain, 3);
    let mut state = WalletState::new(NET);
    run(&mut state, &seed, &[Mock::new("honest", chain.clone())]).unwrap();
    let keys = state.keys.len();

    // Paid at an address it has, and at one it can only derive with the seed.
    push_block(&mut chain, addr(60), vec![]);
    push_block(&mut chain, addr(30), vec![]);
    push_quiet(&mut chain, 300);
    let server = [Mock::new("honest", chain)];
    let opts = SyncOptions {
        keep_blocks: 200,
        ..opts()
    };
    for _ in 0..2 {
        let mut rng = ChaCha20Rng::from_seed([5; 32]);
        let synced = sync(&mut state, None, &server, &opts, &mut rng, |_, _| {});
        assert!(pollster::block_on(synced).unwrap().needs_seed);
        assert_eq!((state.txs.len(), state.keys.len()), (1, keys));
        // The blocks still to be searched for the other addresses aren't dropped.
        assert_eq!(state.base(), 0);
    }

    let report = run_with(&mut state, &seed, &server, &opts).unwrap();
    assert!(!report.needs_seed);
    assert_eq!(state.txs.len(), 2);
    assert!(state.base() > 0);
}

#[test]
fn spare_addresses_let_a_wallet_go_longer_without_its_seed() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    push_quiet(&mut chain, 3);
    let opts = SyncOptions {
        spare_keys: 4,
        ..opts()
    };
    let mut state = WalletState::new(NET);
    let mut rng = ChaCha20Rng::from_seed([5; 32]);
    let server = [Mock::new("honest", chain.clone())];
    let first = sync(&mut state, Some(&seed), &server, &opts, &mut rng, |_, _| {});
    pollster::block_on(first).unwrap();
    // Two spare receiving addresses, so the third payment is the one that needs the seed.
    for paid in 0..3 {
        push_block(&mut chain, seed.key_at(2 * paid).address_hash(), vec![]);
        let server = [Mock::new("honest", chain.clone())];
        let synced = sync(&mut state, None, &server, &opts, &mut rng, |_, _| {});
        let report = pollster::block_on(synced).unwrap();
        assert_eq!((report.new_txs, report.needs_seed), (1, paid == 2));
    }
}

#[test]
fn old_blocks_are_dropped_once_searched() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mine = seed.key_at(0).address_hash();
    let opts = SyncOptions {
        keep_blocks: 200,
        ..opts()
    };
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, mine, vec![]);
    push_quiet(&mut chain, 399);
    let mut state = WalletState::new(NET);
    let sync_to = |state: &mut WalletState, chain: &[Block]| {
        let servers = [
            Mock::new("one", chain.to_vec()),
            Mock::new("two", chain.to_vec()),
        ];
        let report = run_with(state, &seed, &servers, &opts).unwrap();
        assert_eq!(report.warnings, Vec::<String>::new());
        *state = serde_json::from_str(&serde_json::to_string(state).unwrap()).unwrap();
        report
    };
    sync_to(&mut state, &chain);
    assert_eq!((state.base(), state.block_hashes.len()), (201, 200));
    assert_eq!(state.balance().unwrap().spendable, BLOCK_REWARD);

    // It goes on as before: new blocks, a deep reorg, and a fresh comparison of servers.
    push_block(&mut chain, mine, vec![]);
    push_quiet(&mut chain, 20);
    sync_to(&mut state, &chain);
    assert_eq!((state.base(), state.txs.len()), (201, 2));
    chain.truncate(350);
    for _ in 0..100 {
        push_block_after(&mut chain, STRANGER, vec![], 290);
    }
    assert_eq!(sync_to(&mut state, &chain).reorged_blocks, 72);
    assert_eq!((state.base(), state.txs.len()), (250, 1));

    // A vault that may be older starts the search again from the first block.
    push_vault_block(&mut chain, two_of_two(&seed).addr_hash_at(0));
    electuary_client::add_vault(&mut state, two_of_two(&seed), &seed).unwrap();
    sync_to(&mut state, &chain);
    assert_eq!(state.txs.len(), 2);
}

#[test]
fn a_killed_sync_resumes_from_the_last_state_it_reported() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    for i in 0..6 {
        push_block(&mut chain, seed.key_at(2 * i).address_hash(), vec![]);
        push_quiet(&mut chain, 5);
    }
    let mut reported: Vec<WalletState> = Vec::new();
    let server = Mock::new("honest", chain.clone());
    let mut rng = ChaCha20Rng::from_seed([5; 32]);
    let mut state = WalletState::new(NET);
    pollster::block_on(sync(
        &mut state,
        Some(&seed),
        &[server],
        &opts(),
        &mut rng,
        |_, changed| reported.extend(changed.cloned()),
    ))
    .unwrap();
    assert!(reported.iter().any(|s| s.txs.len() == 3));
    for mut s in reported {
        run(&mut s, &seed, &[Mock::new("honest", chain.clone())]).unwrap();
        assert_eq!(s.txs.len(), 6);
    }
}

#[test]
fn the_live_stream_updates_the_wallet() {
    use electuary_client::live::{on_message, Live};
    use electuary_protocol::StreamMessage;

    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut rng = ChaCha20Rng::from_seed([5; 32]);
    let mut chain = vec![NET.genesis_block()];
    push_quiet(&mut chain, 3);
    let server = Mock::new("honest", chain);
    let mut state = WalletState::new(NET);
    run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    let mut take = |state: &mut WalletState, m| on_message(state, &m, &mut rng).unwrap();

    let welcome = |s: &Mock| {
        StreamMessage::Welcome(Status::from_bytes(&s.serve("/v1/status").unwrap()).unwrap())
    };
    assert_eq!(take(&mut state, welcome(&server)), Live::Nothing);

    let pay = |to: Hash32| Transaction {
        coinbase_height: None,
        inputs: Vec::new(),
        outputs: vec![Output {
            addr_version: 1,
            addr_hash: to,
            amount: 7_000,
        }],
        auth: Vec::new(),
    };
    let ours = pay(seed.key_at(0).address_hash());
    let full = |t: &Transaction| StreamMessage::Mempool(server.batch(1, std::slice::from_ref(t)));
    assert_eq!(take(&mut state, full(&pay(STRANGER))), Live::Nothing);
    assert_eq!(take(&mut state, full(&ours)), Live::Changed);
    assert_eq!(take(&mut state, full(&ours)), Live::Nothing);
    assert_eq!(state.balance().unwrap().incoming, 7_000);
    let evict = || StreamMessage::Evict(vec![ours.txid()]);
    assert_eq!(take(&mut state, evict()), Live::Changed);
    assert_eq!(take(&mut state, evict()), Live::Nothing);
    assert_eq!(state.balance().unwrap().incoming, 0);

    // Only a lying server could pass on a payment of more coins than there will ever be.
    let mut absurd = ours.clone();
    absurd.outputs[0].amount = u64::MAX;
    assert_eq!(take(&mut state, full(&absurd)), Live::Nothing);
    absurd.outputs.push(absurd.outputs[0].clone());
    assert_eq!(take(&mut state, full(&absurd)), Live::Nothing);
    server.mempool.borrow_mut().push((7, vec![absurd]));
    run(&mut state, &seed, std::slice::from_ref(&server)).unwrap();
    assert_eq!(state.history().len(), 0);

    // A batch too big to send whole only says that something matched.
    let batch = [pay(STRANGER), ours.clone(), pay([9; 32])];
    let matched = StreamMessage::Mempool(server.batch(2, &batch));
    assert!(matches!(take(&mut state, matched), Live::SyncIn(d) if d.as_secs() >= 2));
    let reorg = StreamMessage::Reorg { fork_height: 2 };
    assert!(matches!(take(&mut state, reorg), Live::SyncIn(d) if d.as_secs() >= 1));
    // Reconnecting after missing a block.
    push_block(&mut server.blocks.borrow_mut(), STRANGER, vec![]);
    assert!(matches!(
        take(&mut state, welcome(&server)),
        Live::SyncIn(_)
    ));
}

#[test]
fn watched_addresses_are_found_without_keys_and_count_towards_no_balance() {
    let donations: Hash32 = [0x77; 32];
    let later: Hash32 = [0x78; 32];
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, donations, vec![]);
    push_block(&mut chain, STRANGER, vec![]);
    push_block(&mut chain, later, vec![]);
    push_block(&mut chain, donations, vec![]);
    let server = Mock::new("honest", chain.clone());
    let follow = |state: &mut WalletState| {
        let mut rng = ChaCha20Rng::from_seed([6u8; 32]);
        let opts = SyncOptions {
            keep_blocks: u64::MAX,
            ..opts()
        };
        let servers = std::slice::from_ref(&server);
        pollster::block_on(sync(state, None, servers, &opts, &mut rng, |_, _| {})).unwrap()
    };

    // No seed and no keys: only the watched address is looked for.
    let mut state = WalletState::new(NET);
    assert!(state.watch(donations));
    assert!(!state.watch(donations));
    assert_eq!(follow(&mut state).new_txs, 2);
    assert!(state.watching.iter().all(|w| w.searched));
    assert_eq!(state.balance().unwrap().spendable, 0);
    assert!(state.history().is_empty());

    // An address watched later is found in the blocks the wallet already holds.
    assert!(state.watch(later));
    assert_eq!(follow(&mut state).new_txs, 1);

    // New blocks are searched for both, and the list survives saving.
    push_block(&mut chain, later, vec![]);
    *server.blocks.borrow_mut() = chain;
    let mut state: WalletState =
        serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
    assert_eq!(follow(&mut state).new_txs, 1);
    assert_eq!(state.txs.len(), 4);

    // Unwatching forgets what concerned only that address.
    state.unwatch(&later);
    assert_eq!(state.txs.len(), 2);
    assert_eq!(state.watching.len(), 1);
}

/// Pushes the public keys of `seed` up to index `upto`, as a host that keeps its seed to itself
/// would.
fn push_public_keys(state: &mut WalletState, seed: &MasterSeed, upto: u32) {
    for i in state.keys.len() as u32..upto {
        state.keys.push(electuary_client::state::KeyEntry {
            index: i,
            pubkey: seed.key_at(i).pubkey,
        });
    }
}

#[test]
fn a_host_that_pushes_public_keys_finds_everything_and_prunes() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mut chain = vec![NET.genesis_block()];
    push_block(&mut chain, seed.key_at(0).address_hash(), vec![]);
    // Just past the first 41 keys, so it's only found once the host pushes more.
    push_block(&mut chain, seed.key_at(41).address_hash(), vec![]);
    push_quiet(&mut chain, 300);
    let servers = [Mock::new("one", chain.clone()), Mock::new("two", chain)];
    // The smallest window prune allows, so this chain gets pruned.
    let opts = SyncOptions {
        keep_blocks: 0,
        ..opts()
    };
    let mut seeded = WalletState::new(NET);
    run_with(&mut seeded, &seed, &servers, &opts).unwrap();

    // The host never gives the library a seed. It pushes the keys a sync asks for, and syncs
    // again until no more are needed.
    let mut state = WalletState::new(NET);
    let mut rng = ChaCha20Rng::from_seed([5; 32]);
    let mut passes = 0;
    loop {
        let wanted = state.required_key_count();
        push_public_keys(&mut state, &seed, wanted);
        let synced = sync(&mut state, None, &servers, &opts, &mut rng, |_, _| {});
        let report = pollster::block_on(synced).unwrap();
        passes += 1;
        if !report.needs_seed {
            break;
        }
        // Nothing is pruned while keys are missing: they may be needed to search old blocks.
        assert_eq!(state.base(), 0);
        assert!(passes < 10, "the key loop should settle");
    }
    // Finding 0 called for key 41, and finding 41 called for more.
    assert_eq!(passes, 3);
    assert_eq!(state.history().len(), 2);
    assert_eq!(state.balance().unwrap(), seeded.balance().unwrap());
    assert_eq!(state.keys.len(), seeded.keys.len());
    assert!(state.base() > 0);
    assert_eq!(state.base(), seeded.base());
}
