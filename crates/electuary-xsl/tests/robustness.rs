//! Every decoder fed thousands of damaged inputs must answer with an error or a value, never a
//! panic or a huge allocation, and every value it accepts must encode back to the same bytes.

use electuary_xsl::filter::{block_filter, decode_filter, filter_matches_any};
use electuary_xsl::params::Network;
use electuary_xsl::types::{Block, BlockHeader, OutPoint, Output, Transaction, TxAuth, TxBump};
use electuary_xsl::types::{RbfShrinkProof, PK_LEN, SIG_LEN};
use electuary_xsl::vault::{base64url_decode, Cosigner, CosignerRole, Vault};
use rand_chacha::ChaCha20Rng;
use rand_core::{RngCore, SeedableRng};

/// `seed` damaged at random: bytes changed, cut off, inserted or removed.
pub fn mutations(seed: &[u8], count: usize, rng_seed: u8) -> Vec<Vec<u8>> {
    let mut rng = ChaCha20Rng::from_seed([rng_seed; 32]);
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let mut m = seed.to_vec();
        for _ in 0..=rng.next_u32() % 4 {
            let pos = if m.is_empty() {
                0
            } else {
                rng.next_u32() as usize % m.len()
            };
            match rng.next_u32() % 6 {
                0 if !m.is_empty() => m[pos] ^= 1 << (rng.next_u32() % 8),
                1 if !m.is_empty() => m[pos] = rng.next_u32() as u8,
                2 => m.truncate(pos),
                3 => m.insert(pos, rng.next_u32() as u8),
                4 if !m.is_empty() => {
                    m.remove(pos);
                }
                // Large varint-looking bytes, to push length fields to extremes.
                _ => m
                    .splice(pos..pos, [0xff, 0xff, 0xff, 0xff, 0x0f])
                    .for_each(drop),
            }
        }
        out.push(m);
    }
    out
}

fn sample_tx() -> Transaction {
    Transaction {
        coinbase_height: None,
        inputs: vec![
            OutPoint {
                height: 5,
                tx_index: 1,
                out_index: 0,
            },
            OutPoint {
                height: 9,
                tx_index: 0,
                out_index: 2,
            },
        ],
        outputs: vec![
            Output {
                addr_version: 1,
                addr_hash: [3; 32],
                amount: 70_000,
            },
            Output {
                addr_version: 2,
                addr_hash: [4; 32],
                amount: 1_000_000,
            },
        ],
        auth: vec![
            TxAuth::SingleSig {
                pubkey: [1; PK_LEN],
                sig: [2; SIG_LEN],
            },
            TxAuth::Multisig {
                threshold: 2,
                pubkeys: vec![[5; PK_LEN], [6; PK_LEN], [7; PK_LEN]],
                sigs: vec![(0, [8; SIG_LEN]), (2, [9; SIG_LEN])],
            },
        ],
    }
}

#[test]
fn transactions_and_bumps_survive_damage() {
    let tx = sample_tx();
    let raw = tx.to_bytes();
    assert_eq!(Transaction::from_bytes(&raw).unwrap(), tx);
    for m in mutations(&raw, 5_000, 1) {
        if let Ok(t) = Transaction::from_bytes(&m) {
            assert_eq!(t.to_bytes(), m, "accepted bytes must be canonical");
        }
    }
    let bump = TxBump {
        tx: tx.clone(),
        shrink_proofs: vec![RbfShrinkProof {
            old_txid: [1; 32],
            auth: tx.auth[0].clone(),
        }],
    };
    let raw = bump.to_bytes();
    assert_eq!(TxBump::from_bytes(&raw).unwrap(), bump);
    for m in mutations(&raw, 3_000, 2) {
        if let Ok(b) = TxBump::from_bytes(&m) {
            assert_eq!(b.to_bytes(), m);
        }
    }
}

#[test]
fn blocks_headers_and_filters_survive_damage() {
    let mut block = Network::Devnet.genesis_block();
    block.transactions.push(sample_tx());
    let raw = block.to_bytes();
    assert_eq!(Block::from_bytes(&raw).unwrap(), block);
    for m in mutations(&raw, 3_000, 3) {
        if let Ok(b) = Block::from_bytes(&m) {
            assert_eq!(b.to_bytes(), m);
            let _ = b.merkle_root_matches();
        }
    }
    let header = block.header.to_bytes();
    for m in mutations(&header, 2_000, 4) {
        if let Ok(h) = BlockHeader::from_bytes(&m) {
            assert_eq!(h.to_bytes().to_vec(), m);
        }
    }
    let filter = block_filter(&block);
    for m in mutations(&filter, 5_000, 5) {
        let _ = decode_filter(&m);
        let _ = filter_matches_any(&[1; 32], &m, &[[3; 32], [4; 32]]);
    }
}

#[test]
fn vault_messages_survive_damage() {
    let key = |b: u8, i: u8| {
        let mut k = [b; PK_LEN];
        k[0] = i;
        k
    };
    let cosigner = |b: u8| Cosigner {
        role: CosignerRole::Phone,
        label: format!("c{b}"),
        pool: (0..3).map(|i| key(b, i)).collect(),
        reserve: vec![key(b, 9)],
    };
    let vault = Vault::new("v".into(), 2, 1, vec![cosigner(1), cosigner(2)]).unwrap();
    let msg = vault.to_xslms(Network::Testnet, [1; 8]);
    let (prefix, b64) = msg.rsplit_once(':').unwrap();
    let body = base64url_decode(b64).unwrap();
    for m in mutations(&body, 3_000, 6) {
        let encoded = format!("{prefix}:{}", electuary_xsl::vault::base64url_encode(&m));
        let _ = Vault::from_xslms(&encoded);
    }
    for m in mutations(msg.as_bytes(), 3_000, 7) {
        if let Ok(s) = std::str::from_utf8(&m) {
            let _ = Vault::from_xslms(s);
            let _ = base64url_decode(s);
        }
    }
}

#[test]
fn payment_messages_survive_damage() {
    use electuary_xsl::partial::{MultisigDescriptor, PartialInput, PartialSig, PartialTx};
    use electuary_xsl::types::SpentOutput;
    use electuary_xsl::vault::{unwrap, wrap};

    let desc = MultisigDescriptor::new(2, vec![[3; PK_LEN], [1; PK_LEN], [2; PK_LEN]]).unwrap();
    let vault = desc.addr_hash();
    let input = |height: u64, version: u8, hash: [u8; 32]| PartialInput {
        outpoint: OutPoint {
            height,
            tx_index: 2,
            out_index: 1,
        },
        spent: SpentOutput {
            txid: [height as u8; 32],
            output: Output {
                addr_version: version,
                addr_hash: hash,
                amount: 900_000,
            },
        },
        coinbase: height == 7,
    };
    let mut p = PartialTx::new(
        vec![
            input(7, 2, vault),
            input(300, 2, vault),
            input(9, 1, [5; 32]),
        ],
        vec![
            Output {
                addr_version: 1,
                addr_hash: [8; 32],
                amount: 1_000_000,
            },
            Output {
                addr_version: 2,
                addr_hash: vault,
                amount: 600_000,
            },
        ],
        vec![desc],
    )
    .unwrap();
    // One signature by a descriptor key and one by a key outside it, so both encodings appear.
    p.signatures = vec![
        PartialSig {
            addr_hash: vault,
            pubkey: [2; PK_LEN],
            sig: [6; SIG_LEN],
        },
        PartialSig {
            addr_hash: [5; 32],
            pubkey: [4; PK_LEN],
            sig: [7; SIG_LEN],
        },
    ];
    let msg = p.to_xslms(Network::Devnet).unwrap();
    assert_eq!(PartialTx::from_xslms(&msg).unwrap(), (Network::Devnet, p));

    // Damaged bodies with a correct check, so they reach the decoder. Anything it accepts must
    // survive another round trip unchanged.
    let body = unwrap(&msg, b'p').unwrap();
    for m in mutations(&body, 5_000, 11) {
        if let Ok((net, decoded)) = PartialTx::from_xslms(&wrap(b'p', m)) {
            let again = decoded.to_xslms(net).unwrap();
            assert_eq!(PartialTx::from_xslms(&again).unwrap(), (net, decoded));
        }
    }
    for m in mutations(msg.as_bytes(), 2_000, 12) {
        if let Ok(s) = std::str::from_utf8(&m) {
            let _ = PartialTx::from_xslms(s);
        }
    }
}

#[test]
fn invites_and_replies_survive_damage() {
    use electuary_xsl::pairing::{Invite, Response};
    use electuary_xsl::vault::{unwrap, wrap};

    let invite = Invite {
        session: [3; 8],
        threshold: 2,
        total: 3,
        name: "Savings".into(),
        role: CosignerRole::Desktop,
        label: "pc".into(),
        key0: [1; PK_LEN],
        callback: Some("http://10.0.0.2:18334/pair".into()),
        account: 4,
        pool_size: 3,
    };
    let reply = Response {
        session: [3; 8],
        role: CosignerRole::Phone,
        label: "phone".into(),
        pool: vec![[2; PK_LEN], [5; PK_LEN], [6; PK_LEN]],
        named: false,
        pop: [9; SIG_LEN],
    };
    let named = Response {
        named: true,
        ..reply.clone()
    };
    let invite_msg = invite.to_xslms(Network::Testnet).unwrap();
    let reply_msg = reply.to_xslms(Network::Testnet).unwrap();

    // Damaged bodies with a correct check reach the decoders; whatever they accept must survive
    // another round trip unchanged. (Scruple accepts a pooled-format message describing a
    // single-key setup, which re-encodes shorter, so compare values rather than bytes.)
    for m in mutations(&unwrap(&invite_msg, b'i').unwrap(), 5_000, 13) {
        if let Ok((net, decoded)) = Invite::from_xslms(&wrap(b'i', m)) {
            let again = decoded.to_xslms(net).unwrap();
            assert_eq!(Invite::from_xslms(&again).unwrap(), (net, decoded));
        }
    }
    let named_msg = named.to_xslms(Network::Testnet).unwrap();
    for (msg, seed) in [(&reply_msg, 14), (&named_msg, 16)] {
        for m in mutations(&unwrap(msg, b'r').unwrap(), 5_000, seed) {
            if let Ok((net, decoded)) = Response::from_xslms(&wrap(b'r', m)) {
                let again = decoded.to_xslms(net).unwrap();
                assert_eq!(Response::from_xslms(&again).unwrap(), (net, decoded));
            }
        }
    }
    for m in mutations(reply_msg.as_bytes(), 2_000, 15) {
        if let Ok(s) = std::str::from_utf8(&m) {
            let _ = Response::from_xslms(s);
            let _ = Invite::from_xslms(s);
        }
    }
}

#[test]
fn device_codes_survive_damage() {
    use electuary_xsl::keys::MasterSeed;
    use electuary_xsl::subseed::SubSeed;

    // From SIP-0003.
    let code = "xslsubAAQEAAABWn92CGnkCjd5NnzggqBeK-VCu4gHnmEUoxdy41lWLnFqzkd39vEQDiKW2KiwXiFR9dQGTaC92OHe0ypmtXupYToe9lA";
    for m in mutations(code.as_bytes(), 5_000, 17) {
        if let Ok(s) = std::str::from_utf8(&m) {
            assert_eq!(SubSeed::from_code(s).is_ok(), s == code);
            let _ = MasterSeed::from_typed(s);
        }
    }
}
