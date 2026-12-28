//! HD keys and signing, matching Scruple's wallet.
//!
//! A wallet's 24 words give a 64-byte BIP39 seed (empty passphrase). Key `i` comes from feeding
//! `BLAKE3("scruple-hd-v1" || seed || u32_le(i))` into a ChaCha20 RNG and running SQIsign key
//! generation with it. Even indices are receive addresses and odd indices are change.
//!
//! A sub-seed is a 64-byte seed too, and gives keys the same way.

use bip39::{Language, Mnemonic};
use rand_chacha::ChaCha20Rng;
use rand_core::{CryptoRng, RngCore, SeedableRng};
use sqisign_rs::{Level1, SigningKey};
use zeroize::Zeroizing;

use crate::subseed::{looks_like_code, SubSeed};
use crate::types::{address_hash_v1, PK_LEN, SIG_LEN};
use crate::Hash32;

/// What someone typed or pasted, as [`MasterSeed::from_typed`] reads it: a recovery phrase in lower
/// case with single spaces, or a sub-seed code without the space around it. Store this form.
pub fn tidy_typed(text: &str) -> Zeroizing<String> {
    let text = text.trim();
    // Never longer than `text`, so it never moves and leaves a copy behind.
    let mut tidy = Zeroizing::new(String::with_capacity(text.len()));
    if looks_like_code(text) {
        tidy.push_str(text);
        return tidy;
    }
    for word in text.split_whitespace() {
        if !tidy.is_empty() {
            tidy.push(' ');
        }
        // The words are all ASCII.
        tidy.extend(word.chars().map(|c| c.to_ascii_lowercase()));
    }
    tidy
}

/// A wallet's 64-byte master seed.
pub struct MasterSeed(Zeroizing<[u8; 64]>);

impl MasterSeed {
    /// Derive the master seed from a BIP39 phrase, as Scruple does (English, no passphrase).
    pub fn from_phrase(phrase: &str) -> Result<Self, String> {
        let mnemonic = Mnemonic::parse_in(Language::English, phrase.trim())
            .map_err(|e| format!("invalid recovery phrase: {e}"))?;
        Ok(Self(Zeroizing::new(mnemonic.to_seed(""))))
    }

    /// Read what someone typed or pasted: a recovery phrase in any case and spacing, or a
    /// sub-seed code (see [`subseed`](crate::subseed)), whose case matters.
    pub fn from_typed(text: &str) -> Result<Self, String> {
        let text = tidy_typed(text);
        if looks_like_code(&text) {
            return SubSeed::from_code(&text).map(SubSeed::into_seed);
        }
        Self::from_phrase(&text)
    }

    /// Wrap raw seed bytes.
    pub fn from_bytes(bytes: [u8; 64]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// The raw seed bytes.
    pub fn as_bytes(&self) -> &[u8; 64] {
        &self.0
    }

    /// The keygen seed for HD index `index`.
    pub fn child_seed(&self, index: u32) -> Zeroizing<[u8; 32]> {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"scruple-hd-v1");
        hasher.update(&*self.0);
        hasher.update(&index.to_le_bytes());
        Zeroizing::new(*hasher.finalize().as_bytes())
    }

    /// The keygen seed for multisig vault key `index` of HD `account`: Scruple's
    /// `BLAKE3("scruple-ms-hd-v1" || seed || u32_le(account) || u32_le(index))`, except that
    /// account 0 index 0 is the ordinary key 0.
    pub fn vault_child_seed(&self, account: u32, index: u32) -> Zeroizing<[u8; 32]> {
        if account == 0 && index == 0 {
            return self.child_seed(0);
        }
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"scruple-ms-hd-v1");
        hasher.update(&*self.0);
        hasher.update(&account.to_le_bytes());
        hasher.update(&index.to_le_bytes());
        Zeroizing::new(*hasher.finalize().as_bytes())
    }

    /// This seed's key pair for multisig vault key `index` of HD `account`. As slow as
    /// [`MasterSeed::key_at`].
    pub fn vault_key_at(&self, account: u32, index: u32) -> KeyPair {
        keypair_from_seed(&self.vault_child_seed(account, index))
    }

    /// Public keys `0..count` of vault `account`: a cosigner's pool. Runs SQIsign key generation
    /// `count` times, spread over every core where threads exist (about 7 seconds for 500 keys
    /// on one laptop core). `progress` is called with the number done so far.
    pub fn vault_pool(
        &self,
        account: u32,
        count: u32,
        progress: &(dyn Fn(u32) + Sync),
    ) -> Vec<[u8; PK_LEN]> {
        let threads = if cfg!(target_arch = "wasm32") {
            1
        } else {
            std::thread::available_parallelism().map_or(1, |n| n.get())
        };
        let threads = threads.clamp(1, count.max(1) as usize);
        let done = std::sync::atomic::AtomicU32::new(0);
        let one = |i: u32| {
            let pk = self.vault_key_at(account, i).pubkey;
            progress(done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1);
            pk
        };
        if threads == 1 {
            return (0..count).map(one).collect();
        }
        let mut pool = vec![[0u8; PK_LEN]; count as usize];
        let per = (count as usize).div_ceil(threads);
        std::thread::scope(|s| {
            for (n, chunk) in pool.chunks_mut(per).enumerate() {
                let one = &one;
                s.spawn(move || {
                    for (j, slot) in chunk.iter_mut().enumerate() {
                        *slot = one((n * per + j) as u32);
                    }
                });
            }
        });
        pool
    }

    /// The key pair at HD index `index`. This runs SQIsign key generation, which takes tens of
    /// milliseconds, so callers should cache public keys.
    pub fn key_at(&self, index: u32) -> KeyPair {
        keypair_from_seed(&self.child_seed(index))
    }
}

fn keypair_from_seed(seed: &[u8; 32]) -> KeyPair {
    let mut rng = ChaCha20Rng::from_seed(*seed);
    let (pk, sk) = sqisign_rs::generate::<Level1>(&mut rng);
    let pubkey: [u8; PK_LEN] = pk
        .to_bytes()
        .as_slice()
        .try_into()
        .expect("Level 1 public keys are 83 bytes");
    KeyPair { pubkey, sk }
}

/// Make a new 24-word phrase from 32 bytes of entropy.
pub fn phrase_from_entropy(entropy: &[u8; 32]) -> String {
    Mnemonic::from_entropy(entropy)
        .expect("32 bytes is valid BIP39 entropy")
        .to_string()
}

/// A signing key and its public key.
pub struct KeyPair {
    /// The 83-byte public key.
    pub pubkey: [u8; PK_LEN],
    sk: SigningKey<Level1>,
}

impl KeyPair {
    /// The v1 address hash of this key.
    pub fn address_hash(&self) -> Hash32 {
        address_hash_v1(&self.pubkey)
    }

    /// Sign `msg` as Scruple's wallet does, returning the 176-byte compressed signature.
    pub fn sign(
        &self,
        msg: &[u8],
        rng: &mut (impl RngCore + CryptoRng),
    ) -> Result<[u8; SIG_LEN], String> {
        for _ in 0..16 {
            if let Ok(sig) = self.sk.sign(msg, rng) {
                if let Ok(bytes) = <[u8; SIG_LEN]>::try_from(sig.compress().to_bytes().as_slice()) {
                    return Ok(bytes);
                }
            }
        }
        Err("SQIsign signing failed 16 times in a row".into())
    }
}
