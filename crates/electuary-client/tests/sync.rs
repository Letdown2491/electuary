//! Sync against in-memory servers, including ones that lie.

use std::cell::RefCell;

use electuary_client::state::WalletState;
use electuary_client::{
    build_payment, sync, Amount, Error, Server, ServerInfo, SyncOptions, SyncReport,
};
use rand_chacha::ChaCha20Rng;
use rand_core::SeedableRng;
use xsl_core::address::Address;
use xsl_core::codec::write_varint;
use xsl_core::filter::{
    block_filter, block_filter_elements, build_filter, filter_hash, filter_header,
    GENESIS_PREV_FILTER_HEADER,
};
use xsl_core::keys::MasterSeed;
use xsl_core::params::{Network, BLOCK_REWARD};
use xsl_core::types::{Block, BlockHeader, Output, Transaction};
use xsl_core::Hash32;

const PHRASE: &str = "legal winner thank year wave sausage worth useful legal winner thank \
    year wave sausage worth useful legal winner thank year wave sausage worth title";
const NET: Network = Network::Devnet;

/// A chain held in memory and served honestly, or with one filter altered.
struct Mock {
    name: &'static str,
    blocks: RefCell<Vec<Block>>,
    /// Height whose filter is served without its first element.
    omit_at: Option<u64>,
}

impl Mock {
    fn new(name: &'static str, blocks: Vec<Block>) -> Self {
        Self {
            name,
            blocks: RefCell::new(blocks),
            omit_at: None,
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
}

impl Server for Mock {
    fn label(&self) -> String {
        self.name.to_string()
    }

    async fn info(&self) -> Result<ServerInfo, Error> {
        let blocks = self.blocks.borrow();
        Ok(ServerInfo {
            network: NET.name().into(),
            genesis_hash: NET.genesis_hash(),
            height: blocks.len() as u64 - 1,
            tip_hash: blocks.last().unwrap().header.block_hash(),
            filter_header: *self.filter_headers().last().unwrap(),
        })
    }

    async fn headers(&self, from: u64, count: u64) -> Result<Vec<u8>, Error> {
        let blocks = self.blocks.borrow();
        Ok(blocks
            .iter()
            .skip(from as usize)
            .take(count as usize)
            .flat_map(|b| b.header.to_bytes())
            .collect())
    }

    async fn filters(&self, from: u64, count: u64) -> Result<Vec<u8>, Error> {
        let len = self.blocks.borrow().len() as u64;
        let mut out = Vec::new();
        for h in from..(from + count).min(len) {
            let f = self.filter(h);
            write_varint(&mut out, f.len() as u64);
            out.extend_from_slice(&f);
        }
        Ok(out)
    }

    async fn filter_header(&self, height: u64) -> Result<(Hash32, Hash32), Error> {
        let hash = self.blocks.borrow()[height as usize].header.block_hash();
        Ok((hash, self.filter_headers()[height as usize]))
    }

    async fn block(&self, height: u64) -> Result<Vec<u8>, Error> {
        Ok(self.blocks.borrow()[height as usize].to_bytes())
    }

    async fn submit_tx(&self, tx: &[u8]) -> Result<Hash32, Error> {
        Ok(Transaction::from_bytes(tx).map_err(Error::new)?.txid())
    }
}

/// Append a block with a coinbase to `reward_to` and the given transactions.
fn push_block(chain: &mut Vec<Block>, reward_to: Hash32, txs: Vec<Transaction>) {
    let height = chain.len() as u64;
    let prev = chain.last().unwrap().header.clone();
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
            timestamp: prev.timestamp + 300,
            target_bits: prev.target_bits,
            nonce: height,
        },
        transactions: all,
    });
}

fn opts() -> SyncOptions {
    SyncOptions {
        now: 4_000_000_000,
        decoys_per_match: 1,
    }
}

fn run<S: Server>(
    state: &mut WalletState,
    seed: &MasterSeed,
    servers: &[S],
) -> Result<SyncReport, Error> {
    let mut rng = ChaCha20Rng::from_seed([5u8; 32]);
    pollster::block_on(sync(state, seed, servers, &opts(), &mut rng, |_| {}))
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
    assert!(report
        .warnings
        .iter()
        .any(|w| w.contains("only one server")));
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
    let mut state = WalletState::new(NET);
    let err = run(&mut state, &seed, &[liar, honest]).unwrap_err();
    assert!(err.0.contains("liar"), "{err}");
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
    assert!(err.0.contains("don't match"), "{err}");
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
