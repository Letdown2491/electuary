//! Release checkpoints: block hashes and filter headers built into each release, one every
//! 1,000 blocks. A wallet's chain must pass through every one of them, and a wallet with a
//! birthday starts syncing at one instead of at genesis.

use electuary_xsl::params::Network;
use electuary_xsl::Hash32;
use rand_core::RngCore;
use serde::{Deserialize, Serialize};

use crate::state::hex_bytes;

/// A block the wallet trusts without checking the chain below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    /// Height of the block, always one less than a multiple of 1,000.
    pub height: u64,
    /// Its hash.
    #[serde(with = "hex_bytes")]
    pub block_hash: Hash32,
    /// The filter header at that height.
    #[serde(with = "hex_bytes")]
    pub filter_header: Hash32,
}

// Made with tools/make-checkpoints.sh from a fully synced server. Only blocks at least 100 deep
// when the release was made go in, so a reorg can't move them.
const MAINNET: &[(u64, &str, &str)] = &[
    (
        999,
        "d9804cf082d7859f4173d671e4de6eb4e155b82e27ea851687a8a9628f0419b4",
        "aa9c134c8d53b66e1a51d10fd5bc2c85891a26fdfdbeec29e63d2dfd185f9ab6",
    ),
    (
        1999,
        "6214b655e34e9bc397f866f9db49e0071886a9418b0efef6d0b59e4e2ec5c88d",
        "d40103804b3dd637718e9da255ced066555f9cdd6a7897f14d5791d3fd0f6324",
    ),
    (
        2999,
        "4e6e186aa96f104d070a7be626ae0756a2efd0c553ac460197d1d7b5d3271af1",
        "74be9d3f4035874a0c0b099215fc06ae3fdd43f4f17a6b6b35f99f9ddd17c080",
    ),
    (
        3999,
        "59b9f3d141d26c04f0fdc1617de131963919bd67705f30f13851289423405b26",
        "d3f773b8275c62489f78da96851039dc539c1a6c83c432160300d25699923f55",
    ),
    (
        4999,
        "2ed306b7964d24e4364ba88246b5cdc7e739822ff52cfa827c4d8bea3198e8a5",
        "11c36ca6e72768e8b01b374737cf92d8e6404977e75533610e89152c50108e52",
    ),
    (
        5999,
        "e07d3f4015b29d9348d899d06ecd800c664c77a07b4b4a709620591a4e359db8",
        "cbc9cefd2b687034e6b7a34cc6992781003d2ee3d81fc58bd0f926c83798b41d",
    ),
];
const TESTNET: &[(u64, &str, &str)] = &[];

/// The checkpoints built into this release, lowest first.
pub fn release_checkpoints(network: Network) -> Vec<Checkpoint> {
    let list = match network {
        Network::Mainnet => MAINNET,
        Network::Testnet => TESTNET,
        _ => &[],
    };
    list.iter()
        .map(|(height, hash, fh)| Checkpoint {
            height: *height,
            block_hash: decode(hash),
            filter_header: decode(fh),
        })
        .collect()
}

fn decode(s: &str) -> Hash32 {
    electuary_xsl::hash_from_hex(s).expect("checkpoints are 32-byte hex")
}

/// The birthday to give a wallet made now: the block after this release's newest checkpoint.
/// It can't hold coins from before then, and every wallet on the same release gets the same
/// birthday, so it says nothing about when this one was made.
pub fn new_wallet_birthday(network: Network) -> u64 {
    release_checkpoints(network)
        .last()
        .map_or(0, |c| c.height + 1)
}

/// The checkpoint to start a first sync from, for a wallet born at `birthday` on a chain whose
/// tip is `tip`: the newest one below the birthday, then a random zero to two further back (or genesis), so
/// the starting point doesn't pin down the birthday someone typed in.
pub fn starting_checkpoint(
    checkpoints: &[Checkpoint],
    birthday: u64,
    tip: u64,
    rng: &mut impl RngCore,
) -> Option<Checkpoint> {
    let usable: Vec<&Checkpoint> = checkpoints
        .iter()
        .filter(|c| c.height < birthday && c.height < tip)
        .collect();
    let back = (rng.next_u32() % 3) as usize;
    // Stepping back past the first checkpoint means starting at genesis.
    usable.len().checked_sub(1 + back).map(|i| *usable[i])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_checkpoints_are_well_formed() {
        for net in [Network::Mainnet, Network::Testnet] {
            let cps = release_checkpoints(net);
            for (i, c) in cps.iter().enumerate() {
                assert_eq!(c.height % 1_000, 999);
                assert!(i == 0 || cps[i - 1].height < c.height);
            }
        }
        assert_eq!(new_wallet_birthday(Network::Mainnet), 6_000);
    }
}
