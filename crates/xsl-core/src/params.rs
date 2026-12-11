//! Per-network constants and the genesis block.

use crate::types::{blake3_domain, Block, BlockHeader, Output, Transaction, ADDR_VERSION_V1};
use crate::Hash32;

/// Grains in one XSL.
pub const GRAINS_PER_XSL: u64 = 100_000_000;
/// Reward of every block, in grains.
pub const BLOCK_REWARD: u64 = GRAINS_PER_XSL;
/// Block version.
pub const BLOCK_VERSION: u8 = 1;
/// Smallest output nodes relay, in grains.
pub const DUST_FLOOR: u64 = 5_000;
/// Lowest fee rate nodes relay, in grains per byte.
pub const MIN_RELAY_FEE_PER_BYTE: u64 = 1;
/// Most outputs in a transaction nodes relay.
pub const MAX_STANDARD_TX_OUTPUTS: usize = 64;
/// Largest transaction, in bytes.
pub const MAX_TX_SIZE: usize = 100_000;
/// How far ahead of the local clock a block's timestamp may be, in seconds.
pub const MAX_FUTURE_BLOCK_TIME: u64 = 1_200;
/// Number of earlier timestamps whose median a new block's timestamp must exceed.
pub const MEDIAN_TIME_SPAN: usize = 11;

/// A Scruple network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Network {
    /// The main network.
    Mainnet,
    /// The public test network.
    Testnet,
    /// Local development networks.
    Devnet,
}

impl Network {
    /// The lowercase name Scruple uses, as its RPC `info` reports it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Mainnet => "mainnet",
            Self::Testnet => "testnet",
            Self::Devnet => "devnet",
        }
    }

    /// Parse a lowercase network name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "mainnet" => Some(Self::Mainnet),
            "testnet" => Some(Self::Testnet),
            "devnet" => Some(Self::Devnet),
            _ => None,
        }
    }

    /// The Bech32m prefix of this network's addresses.
    pub fn address_hrp(self) -> &'static str {
        match self {
            Self::Mainnet => "xsl",
            Self::Testnet => "txsl",
            Self::Devnet => "dxsl",
        }
    }

    /// Blocks a coinbase output must wait before it can be spent.
    pub fn coinbase_maturity(self) -> u64 {
        match self {
            Self::Mainnet => 24,
            Self::Testnet => 6,
            Self::Devnet => 2,
        }
    }

    fn genesis_timestamp(self) -> u64 {
        match self {
            Self::Mainnet => 1_796_421_600,
            Self::Testnet | Self::Devnet => 1_796_256_000,
        }
    }

    fn genesis_seed(self) -> &'static [u8] {
        match self {
            Self::Mainnet => b"scruple-mainnet-genesis-v1",
            Self::Testnet => b"scruple-testnet-genesis-v1",
            Self::Devnet => b"scruple-devnet-genesis-v1",
        }
    }

    fn initial_target_bits(self) -> u32 {
        match self {
            Self::Mainnet => 0x1e0f_ffff,
            Self::Testnet => 0x1f0f_ffff,
            Self::Devnet => 0x200f_ffff,
        }
    }

    /// The genesis block, built the way Scruple builds it.
    pub fn genesis_block(self) -> Block {
        let mut data = self.genesis_seed().to_vec();
        data.extend_from_slice(&self.genesis_timestamp().to_le_bytes());
        let commitment = blake3_domain(b"scruple-genesis-v1", &data);
        let coinbase = Transaction {
            coinbase_height: Some(0),
            inputs: Vec::new(),
            outputs: vec![Output {
                addr_version: ADDR_VERSION_V1,
                addr_hash: commitment,
                amount: BLOCK_REWARD,
            }],
            auth: Vec::new(),
        };
        let transactions = vec![coinbase];
        let header = BlockHeader {
            version: BLOCK_VERSION,
            prev_hash: commitment,
            merkle_root: Block::compute_merkle_root(&transactions),
            timestamp: self.genesis_timestamp(),
            target_bits: self.initial_target_bits(),
            nonce: 0,
        };
        Block {
            header,
            transactions,
        }
    }

    /// The genesis block's hash.
    pub fn genesis_hash(self) -> Hash32 {
        self.genesis_block().header.block_hash()
    }
}
