//! Generates `docs/vectors/filters-v1.json`.
//!
//! The blocks are built and encoded with the real `scruple` crate: real HD keys, real SQIsign
//! signatures over real sighashes, and Scruple's own Merkle roots and block hashes. The filter
//! set of each block is taken from Scruple's types (`Output::addr_hash`, `TxAuth::addr_hash`),
//! and the filters are built with `electuary-xsl`. `tools/check_filter_vectors.py` then checks every
//! value from the raw block bytes alone, with code that shares nothing with either crate.
//!
//! Signing uses a seeded ChaCha20 RNG, so running this twice gives identical output.
//!
//! The blocks are not a valid chain: they carry no proof of work and spend coinbase outputs
//! without waiting for maturity. Filters don't depend on either.

use std::collections::BTreeSet;

use rand_chacha::ChaCha20Rng;
use rand_core::SeedableRng;
use scruple::chain::genesis_block;
use scruple::crypto::{
    address_hash_from_pubkey, derive_child_seed, generate_keypair_from_seed, multisig_address_hash,
    verify_signature, Hash32, PK_LEN, SIG_LEN,
};
use scruple::params::{Network, NetworkParams, BLOCK_REWARD, BLOCK_VERSION};
use scruple::types::{Block, BlockHeader, OutPoint, Output, Transaction, TxAuth, Utxo};
use serde_json::{json, Value};
use sqisign_rs::{Level1, SigningKey};
use electuary_xsl::filter;

const SCRUPLE_TAG: &str = "v0.0.6";
const BLOCK_SPACING_SECS: u64 = 300;

struct Key {
    pk: [u8; PK_LEN],
    sk: SigningKey<Level1>,
}

impl Key {
    fn addr(&self) -> Hash32 {
        address_hash_from_pubkey(&self.pk)
    }
}

struct Signer {
    rng: ChaCha20Rng,
}

impl Signer {
    /// Scruple's `sign_message`, with a seeded RNG in place of `OsRng`.
    fn sign(&mut self, key: &Key, msg: &[u8]) -> [u8; SIG_LEN] {
        for _ in 0..16 {
            if let Ok(sig) = key.sk.sign(msg, &mut self.rng) {
                let bytes = sig.compress().to_bytes();
                if let Ok(arr) = <[u8; SIG_LEN]>::try_from(bytes.as_slice()) {
                    verify_signature(&key.pk, msg, &arr).expect("fresh signature verifies");
                    return arr;
                }
            }
        }
        panic!("signing failed 16 times");
    }
}

/// A spendable output the generator knows about.
#[derive(Clone)]
struct Coin {
    outpoint: OutPoint,
    utxo: Utxo,
}

struct Builder {
    params: NetworkParams,
    blocks: Vec<Block>,
    signer: Signer,
}

impl Builder {
    fn height(&self) -> u64 {
        self.blocks.len() as u64
    }

    /// Append a block holding a coinbase paying `reward_to`, then `txs`.
    fn push_block(&mut self, reward_to: Output, txs: Vec<Transaction>) -> &Block {
        let height = self.height();
        let mut coinbase = Transaction::new_coinbase_to(
            height,
            reward_to.addr_version,
            reward_to.addr_hash,
            reward_to.amount,
        );
        coinbase.outputs.sort();
        let mut all = vec![coinbase];
        all.extend(txs);
        let prev = self
            .blocks
            .last()
            .expect("genesis first")
            .header
            .block_hash();
        let header = BlockHeader {
            version: BLOCK_VERSION,
            prev_hash: prev,
            merkle_root: Block::compute_merkle_root(&all),
            timestamp: self.params.genesis_timestamp + height * BLOCK_SPACING_SECS,
            target_bits: self.params.initial_target_bits,
            nonce: 0,
        };
        self.blocks.push(Block {
            header,
            transactions: all,
        });
        self.blocks.last().expect("just pushed")
    }

    /// The coins `tx_index` of block `height` created, in output order.
    fn coins(&self, height: u64, tx_index: u32) -> Vec<Coin> {
        let tx = &self.blocks[height as usize].transactions[tx_index as usize];
        let txid = tx.txid();
        tx.outputs
            .iter()
            .enumerate()
            .map(|(i, out)| Coin {
                outpoint: OutPoint {
                    height,
                    tx_index,
                    out_index: i as u32,
                },
                utxo: Utxo {
                    txid,
                    output: out.clone(),
                    is_coinbase: tx.is_coinbase(),
                },
            })
            .collect()
    }

    /// Build a signed spend. `owners` maps each spent address to the keys that sign for it: one
    /// key for a v1 address, or `(threshold, all keys sorted, signer indices)` for v2.
    fn spend(
        &mut self,
        mut coins: Vec<Coin>,
        mut outputs: Vec<Output>,
        owners: &[(Hash32, Auth<'_>)],
    ) -> Transaction {
        coins.sort_by_key(|c| c.outpoint);
        outputs.sort();
        let mut tx = Transaction {
            coinbase_height: None,
            inputs: coins.iter().map(|c| c.outpoint).collect(),
            outputs,
            auth: Vec::new(),
        };
        let spent: Vec<Utxo> = coins.iter().map(|c| c.utxo.clone()).collect();
        let sighash = tx.sighash(&spent);

        let spent_addrs: BTreeSet<(u8, Hash32)> = coins
            .iter()
            .map(|c| (c.utxo.output.addr_version, c.utxo.output.addr_hash))
            .collect();
        for (version, addr) in spent_addrs {
            let (_, auth) = owners
                .iter()
                .find(|(a, _)| *a == addr)
                .expect("every spent address has an owner");
            let entry = match auth {
                Auth::Single(key) => {
                    assert_eq!(version, 1);
                    TxAuth::single_sig(key.pk, self.signer.sign(key, &sighash))
                }
                Auth::Multi {
                    threshold,
                    keys,
                    signers,
                } => {
                    assert_eq!(version, 2);
                    let pubkeys: Vec<[u8; PK_LEN]> = keys.iter().map(|k| k.pk).collect();
                    let sigs = signers
                        .iter()
                        .map(|&i| (i, self.signer.sign(keys[i as usize], &sighash)))
                        .collect();
                    TxAuth::multisig(*threshold, pubkeys, sigs)
                }
            };
            assert_eq!(entry.addr_hash(), addr);
            tx.auth.push(entry);
        }
        tx
    }
}

enum Auth<'a> {
    Single(&'a Key),
    Multi {
        threshold: u8,
        keys: Vec<&'a Key>,
        signers: Vec<u8>,
    },
}

/// The filter set of a block, taken from Scruple's own types.
fn filter_elements(block: &Block) -> Vec<Hash32> {
    let mut set = BTreeSet::new();
    for tx in &block.transactions {
        for out in &tx.outputs {
            set.insert(out.addr_hash);
        }
        for auth in &tx.auth {
            set.insert(auth.addr_hash());
        }
    }
    set.into_iter().collect()
}

/// Deterministic stand-in addresses for outputs nobody will spend.
fn filler_addr(i: u32) -> Hash32 {
    scruple::crypto::blake3_domain(b"electuary-vector-filler", &i.to_le_bytes())
}

fn hexes(items: &[Hash32]) -> Vec<String> {
    items.iter().map(hex::encode).collect()
}

fn main() {
    let params = NetworkParams::for_network(Network::Mainnet);
    let master_seed = [0x42u8; 64];
    let mut keys: Vec<Key> = (0..10)
        .map(|i| {
            let (pk, sk) = generate_keypair_from_seed(derive_child_seed(&master_seed, i));
            Key {
                pk,
                sk: SigningKey::<Level1>::from_bytes(&sk).expect("valid secret key"),
            }
        })
        .collect();
    let unused = keys.pop().expect("ten keys"); // never paid: must not match any filter

    let mut b = Builder {
        params,
        blocks: vec![genesis_block(&params)],
        signer: Signer {
            rng: ChaCha20Rng::from_seed([7u8; 32]),
        },
    };
    let mut names = vec!["mainnet genesis: one coinbase output to the burn commitment"];
    let k = &keys;
    let v1 = |key: &Key, amount: u64| Output::new_v1(key.addr(), amount);

    // Height 1: a coinbase to k0.
    b.push_block(v1(&k[0], BLOCK_REWARD), vec![]);
    names.push("coinbase only, to a v1 address");

    // Height 2: k0 pays k2..k6 and takes change back to itself, so k0 is in the block as both an
    // output and a spending address, and appears in the set once.
    let coins = b.coins(1, 0);
    let mut outs: Vec<Output> = (2..=6).map(|i| v1(&k[i], 10_000_000)).collect();
    outs.push(v1(&k[0], BLOCK_REWARD - 50_000_000 - 20_000));
    let tx = b.spend(coins, outs, &[(k[0].addr(), Auth::Single(&k[0]))]);
    b.push_block(v1(&k[1], BLOCK_REWARD), vec![tx]);
    names.push("single-sig spend with change to the spending address");

    // Height 3: a 2-of-3 multisig address is created, and a spend from four addresses (over
    // 1,024 bytes, so BLAKE3 hashes it as a tree) pays 300 filler addresses.
    let mut ms_keys: Vec<&Key> = vec![&k[7], &k[8], &k[1]];
    ms_keys.sort_by_key(|key| key.pk);
    let ms_pks: Vec<[u8; PK_LEN]> = ms_keys.iter().map(|key| key.pk).collect();
    let ms_addr = multisig_address_hash(2, &ms_pks).expect("valid multisig");
    let h2 = b.coins(2, 1);
    let find = |coins: &[Coin], key: &Key| -> Coin {
        coins
            .iter()
            .find(|c| c.utxo.output.addr_hash == key.addr())
            .expect("coin exists")
            .clone()
    };
    let tx_a = b.spend(
        vec![find(&h2, &k[0]), find(&h2, &k[2])],
        vec![Output::new_v2(ms_addr, 60_000_000), v1(&k[7], 9_000_000)],
        &[
            (k[0].addr(), Auth::Single(&k[0])),
            (k[2].addr(), Auth::Single(&k[2])),
        ],
    );
    let tx_b = b.spend(
        (3..=6).map(|i| find(&h2, &k[i])).collect(),
        (0..300)
            .map(|i| Output::new_v1(filler_addr(i), 100_000))
            .collect(),
        &(3..=6)
            .map(|i| (k[i].addr(), Auth::Single(&k[i])))
            .collect::<Vec<_>>(),
    );
    let mut txs = vec![tx_a, tx_b];
    txs.sort_by_key(|tx| tx.txid());
    b.push_block(v1(&k[1], BLOCK_REWARD), txs);
    names.push("multisig output, a four-address spend, and 300 outputs");

    // Height 4: the multisig coin is spent by signers 0 and 2, paying k7 again (address reuse
    // across blocks) and a fresh multisig change output. The coinbase pays the multisig address.
    let ms_coin = b
        .coins(3, 0)
        .into_iter()
        .chain(b.coins(3, 1))
        .chain(b.coins(3, 2))
        .find(|c| c.utxo.output.addr_hash == ms_addr)
        .expect("multisig coin");
    let tx = b.spend(
        vec![ms_coin],
        vec![v1(&k[7], 30_000_000), Output::new_v2(ms_addr, 29_000_000)],
        &[(
            ms_addr,
            Auth::Multi {
                threshold: 2,
                keys: ms_keys.clone(),
                signers: vec![0, 2],
            },
        )],
    );
    b.push_block(Output::new_v2(ms_addr, BLOCK_REWARD), vec![tx]);
    names.push("2-of-3 multisig spend; coinbase to the multisig address");

    // Assemble the block vectors and the filter-header chain.
    let mut block_vectors = Vec::new();
    let mut prev_header = filter::GENESIS_PREV_FILTER_HEADER;
    for (height, (block, name)) in b.blocks.iter().zip(&names).enumerate() {
        let bytes = block.to_bytes();
        assert_eq!(Block::from_bytes(&bytes).expect("decodes"), *block);
        assert_eq!(
            Block::compute_merkle_root(&block.transactions),
            block.header.merkle_root
        );
        let key = block.header.block_hash();
        let elements = filter_elements(block);
        let filter_bytes = filter::build_filter(&key, &elements);
        let (n, values) = filter::decode_filter(&filter_bytes).expect("own filter decodes");
        assert_eq!(n as usize, elements.len());
        for e in &elements {
            assert!(filter::filter_matches_any(&key, &filter_bytes, &[*e]).unwrap());
        }
        let not_in_block: Vec<Hash32> = vec![unused.addr(), filler_addr(1_000_000)];
        assert!(!filter::filter_matches_any(&key, &filter_bytes, &not_in_block).unwrap());
        let fhash = filter::filter_hash(&filter_bytes);
        let fheader = filter::filter_header(&fhash, &prev_header);
        block_vectors.push(json!({
            "name": name,
            "height": height,
            "block": hex::encode(&bytes),
            "block_hash": hex::encode(key),
            "elements": hexes(&elements),
            "values": values,
            "filter": hex::encode(&filter_bytes),
            "filter_hash": hex::encode(fhash),
            "prev_filter_header": hex::encode(prev_header),
            "filter_header": hex::encode(fheader),
            "not_in_block": hexes(&not_in_block),
        }));
        prev_header = fheader;
    }

    // Plain GCS cases, independent of any block.
    let gcs_key: Hash32 = scruple::crypto::blake3_domain(b"electuary-vector-key", b"");
    let gcs_cases: Vec<(&str, Vec<Hash32>)> = vec![
        ("empty set", vec![]),
        ("one element", vec![filler_addr(10_000)]),
        (
            "duplicates are removed before hashing",
            vec![
                filler_addr(1),
                filler_addr(2),
                filler_addr(1),
                filler_addr(2),
            ],
        ),
        (
            "1,000 elements",
            (0..1_000).map(|i| filler_addr(20_000 + i)).collect(),
        ),
    ];
    let gcs_vectors: Vec<Value> = gcs_cases
        .into_iter()
        .map(|(name, elements)| {
            let filter_bytes = filter::build_filter(&gcs_key, &elements);
            let (n, values) = filter::decode_filter(&filter_bytes).expect("decodes");
            json!({
                "name": name,
                "key": hex::encode(gcs_key),
                "elements": hexes(&elements),
                "n": n,
                "values": values,
                "filter": hex::encode(&filter_bytes),
                "filter_hash": hex::encode(filter::filter_hash(&filter_bytes)),
            })
        })
        .collect();

    let mempool_keys: Vec<Value> = [0u64, 1, 1_796_421_600_000]
        .into_iter()
        .map(|id| json!({"batch_id": id, "key": hex::encode(filter::mempool_filter_key(id))}))
        .collect();

    let out = json!({
        "spec": "docs/filters-v1.md",
        "generated_by": "tools/scruple-compat",
        "scruple_version": SCRUPLE_TAG,
        "network": "mainnet",
        "parameters": {
            "filter_type": filter::FILTER_TYPE_V1,
            "P": filter::P,
            "M": filter::M,
        },
        "blocks": block_vectors,
        "gcs": gcs_vectors,
        "mempool_keys": mempool_keys,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&out).expect("serializes")
    );
}
