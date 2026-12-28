//! Scruple's consensus data formats for wallets.
//!
//! This crate reimplements the parts of the `scruple` crate a wallet needs (types, the canonical
//! codec, address and sighash hashing, the Merkle root, LWMA, HD derivation, and transaction
//! building and signing) without the node's native dependencies, so it builds for Android, iOS
//! and WASM. Test vectors generated from the real `scruple` crate check that every encoding and
//! hash matches it byte for byte.
//!
//! Multisig vaults are here too, as Scruple's wallets handle them: the vault itself
//! ([`vault`]), the invites and replies that make one ([`pairing`]), and the payments cosigners
//! pass between them ([`partial`]).
//!
//! It also holds the compact block filter format from `docs/filters-v1.md`, which both the
//! server and the wallet use.

pub mod address;
pub mod check;
pub mod codec;
pub mod filter;
pub mod keys;
pub mod pairing;
pub mod params;
pub mod partial;
pub mod pow;
pub mod subseed;
pub mod tx;
pub mod types;
pub mod vault;

/// A 32-byte hash.
pub type Hash32 = [u8; 32];

/// A hash written as 64 hex characters, in either case.
pub fn hash_from_hex(s: &str) -> Option<Hash32> {
    let mut out = [0u8; 32];
    hex::decode_to_slice(s, &mut out).ok()?;
    Some(out)
}
