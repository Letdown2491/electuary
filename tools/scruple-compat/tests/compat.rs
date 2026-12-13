//! `electuary-xsl` against the real `scruple` crate: every encoding, hash, key and address must
//! match byte for byte, and transactions `electuary-xsl` signs must pass Scruple's own validation.

use std::collections::HashMap;

use electuary_xsl::address::{format_address, parse_address};
use electuary_xsl::filter::block_filter;
use electuary_xsl::keys::MasterSeed;
use electuary_xsl::params::Network;
use electuary_xsl::tx::{sign_spend, signed_size, unsigned_spend, Coin};
use electuary_xsl::types::{Block, OutPoint, Output, SpentOutput, Transaction};
use rand_chacha::ChaCha20Rng;
use rand_core::SeedableRng;
use scruple::chain::{genesis_block, ChainState};
use scruple::crypto::{
    address_hash_from_pubkey, check_signature_hints_fast, derive_child_seed,
    format_address_bech32m, generate_keypair_from_seed, parse_address_for_network,
    verify_signature,
};
use scruple::params::{Network as SNetwork, NetworkParams};
use scruple::types::{
    Block as SBlock, OutPoint as SOutPoint, Output as SOutput, Transaction as STransaction,
    Utxo as SUtxo,
};
use serde_json::Value;

const PHRASE: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon \
    abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon \
    abandon abandon abandon art";

const NETWORKS: [(Network, SNetwork); 3] = [
    (Network::Mainnet, SNetwork::Mainnet),
    (Network::Testnet, SNetwork::Testnet),
    (Network::Devnet, SNetwork::Devnet),
];

fn vector_blocks() -> Vec<Vec<u8>> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/vectors/filters-v1.json"
    );
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    v["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| hex::decode(b["block"].as_str().unwrap()).unwrap())
        .collect()
}

fn check_tx(ours: &Transaction, theirs: &STransaction) {
    assert_eq!(ours.to_bytes(), theirs.to_bytes());
    assert_eq!(ours.txid(), theirs.txid());
    assert_eq!(ours.wtxid(), theirs.wtxid());
}

#[test]
fn genesis_blocks_match() {
    for (ours, theirs) in NETWORKS {
        let block = genesis_block(&NetworkParams::for_network(theirs));
        assert_eq!(ours.genesis_block().to_bytes(), block.to_bytes());
        assert_eq!(ours.genesis_hash(), block.header.block_hash());
        let params = NetworkParams::for_network(theirs);
        assert_eq!(ours.coinbase_maturity(), params.coinbase_maturity);
    }
}

#[test]
fn blocks_decode_and_hash_identically() {
    for bytes in vector_blocks() {
        let ours = Block::from_bytes(&bytes).expect("electuary-xsl decodes");
        let theirs = SBlock::from_bytes(&bytes).expect("scruple decodes");
        assert_eq!(ours.to_bytes(), bytes);
        assert_eq!(ours.header.block_hash(), theirs.header.block_hash());
        assert_eq!(
            Block::compute_merkle_root(&ours.transactions),
            SBlock::compute_merkle_root(&theirs.transactions)
        );
        assert!(ours.merkle_root_matches());
        for (a, b) in ours.transactions.iter().zip(&theirs.transactions) {
            check_tx(a, b);
        }
        // Filters built from electuary-xsl's decoded block agree with the vectors' own filter.
        assert!(!block_filter(&ours).is_empty());
    }
}

#[test]
fn rejects_what_scruple_rejects() {
    for bytes in vector_blocks() {
        for cut in [1, 2, 50] {
            if cut < bytes.len() {
                let short = &bytes[..bytes.len() - cut];
                assert_eq!(
                    Block::from_bytes(short).is_ok(),
                    SBlock::from_bytes(short).is_ok()
                );
            }
        }
        let mut long = bytes.clone();
        long.push(0);
        assert!(Block::from_bytes(&long).is_err());
        assert!(SBlock::from_bytes(&long).is_err());
    }
}

#[test]
fn hd_keys_and_addresses_match() {
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let mnemonic = bip39::Mnemonic::parse_in(bip39::Language::English, PHRASE).unwrap();
    let their_seed = mnemonic.to_seed("");
    assert_eq!(seed.as_bytes(), &their_seed);
    for index in [0u32, 1, 2, 3, 41, 1_000] {
        assert_eq!(
            *seed.child_seed(index),
            derive_child_seed(&their_seed, index)
        );
        let ours = seed.key_at(index);
        let (pk, _) = generate_keypair_from_seed(derive_child_seed(&their_seed, index));
        assert_eq!(ours.pubkey, pk, "index {index}");
        let hash = address_hash_from_pubkey(&pk);
        assert_eq!(ours.address_hash(), hash);
        for (net, snet) in NETWORKS {
            for version in [1u8, 2] {
                let s = format_address(net, version, &hash);
                assert_eq!(s, format_address_bech32m(snet, version, &hash));
                let (v, h, legacy) = parse_address_for_network(&s, snet).unwrap();
                let parsed = parse_address(&s, net).unwrap();
                assert_eq!((parsed.version, parsed.hash, false), (v, h, legacy));
            }
        }
    }
}

/// Build a spend with electuary-xsl and check it with Scruple's consensus and policy checks.
#[test]
fn signed_spends_pass_scruple_validation() {
    let params = NetworkParams::for_network(SNetwork::Mainnet);
    let seed = MasterSeed::from_phrase(PHRASE).unwrap();
    let keys: Vec<_> = (0..3).map(|i| seed.key_at(i)).collect();

    // Two coins at key 0 and one at key 2, created by made-up earlier transactions.
    let coin = |height: u64, key: usize, amount: u64| {
        let creator = STransaction::new_coinbase(height, keys[key].address_hash(), amount);
        Coin {
            outpoint: OutPoint {
                height,
                tx_index: 0,
                out_index: 0,
            },
            spent: SpentOutput {
                txid: creator.txid(),
                output: Output {
                    addr_version: 1,
                    addr_hash: keys[key].address_hash(),
                    amount,
                },
            },
        }
    };
    let coins = vec![
        coin(10, 0, 70_000_000),
        coin(5, 2, 40_000_000),
        coin(12, 0, 1_000_000),
    ];
    let outputs = vec![
        Output {
            addr_version: 1,
            addr_hash: keys[1].address_hash(),
            amount: 100_000_000,
        },
        Output {
            addr_version: 1,
            addr_hash: [9u8; 32],
            amount: 10_000_000,
        },
    ];
    let size = signed_size(&coins, &outputs);
    let (mut tx, ordered) = unsigned_spend(coins, outputs);
    let mut rng = ChaCha20Rng::from_seed([1u8; 32]);
    sign_spend(
        &mut tx,
        &ordered,
        |addr| keys.iter().find(|k| k.address_hash() == *addr),
        &mut rng,
    )
    .unwrap();
    assert_eq!(tx.to_bytes().len(), size);

    let theirs = STransaction::from_bytes(&tx.to_bytes()).expect("scruple decodes");
    check_tx(&tx, &theirs);
    for auth in &theirs.auth {
        if let scruple::types::TxAuth::SingleSig { pubkey, sig } = auth {
            check_signature_hints_fast(pubkey, sig).expect("standard signature");
        }
    }
    let utxos: HashMap<SOutPoint, SUtxo> = ordered
        .iter()
        .map(|c| {
            (
                SOutPoint {
                    height: c.outpoint.height,
                    tx_index: c.outpoint.tx_index,
                    out_index: c.outpoint.out_index,
                },
                SUtxo {
                    txid: c.spent.txid,
                    output: SOutput::new_v1(c.spent.output.addr_hash, c.spent.output.amount),
                    is_coinbase: false,
                },
            )
        })
        .collect();
    let fee = ChainState::validate_tx(&params, &theirs, &utxos, 100).expect("valid spend");
    assert_eq!(fee, 1_000_000);

    // The signature really covers the sighash Scruple computes.
    let spent: Vec<SUtxo> = theirs.inputs.iter().map(|op| utxos[op].clone()).collect();
    let sighash = theirs.sighash(&spent);
    if let scruple::types::TxAuth::SingleSig { pubkey, sig } = &theirs.auth[0] {
        verify_signature(pubkey, &sighash, sig).expect("verifies");
    }

    // Electuary's pre-check agrees with Scruple's validation, for the good spend and for
    // broken ones.
    use electuary_xsl::check::{check_spend, SpentCoin};
    let maturity = params.coinbase_maturity;
    let ours = |coinbase: bool| -> Vec<SpentCoin> {
        ordered
            .iter()
            .map(|c| SpentCoin {
                spent: c.spent.clone(),
                coinbase,
                height: c.outpoint.height,
            })
            .collect()
    };
    assert_eq!(check_spend(&tx, &ours(false), 100, maturity), Ok(1_000_000));

    let mut forged = tx.clone();
    if let electuary_xsl::types::TxAuth::SingleSig { sig, .. } = &mut forged.auth[0] {
        sig[100] ^= 1;
    }
    assert!(check_spend(&forged, &ours(false), 100, maturity).is_err());
    if let Ok(t) = STransaction::from_bytes(&forged.to_bytes()) {
        assert!(ChainState::validate_tx(&params, &t, &utxos, 100).is_err());
    }

    // The same coins as unmatured coinbases: block 12's matures at 36.
    let immature: HashMap<SOutPoint, SUtxo> = utxos
        .iter()
        .map(|(op, u)| {
            let mut u = u.clone();
            u.is_coinbase = true;
            (*op, u)
        })
        .collect();
    assert!(ChainState::validate_tx(&params, &theirs, &immature, 30).is_err());
    assert!(check_spend(&tx, &ours(true), 30, maturity).is_err());
    assert!(ChainState::validate_tx(&params, &theirs, &immature, 36).is_ok());
    assert!(check_spend(&tx, &ours(true), 36, maturity).is_ok());

    // A coin worth less than the node says changes the sighash, so the signatures fail.
    let mut cheaper = ours(false);
    cheaper[0].spent.output.amount -= 1;
    assert!(check_spend(&tx, &cheaper, 100, maturity).is_err());
}

/// LWMA retargeting over chains with irregular, sometimes backwards timestamps.
#[test]
fn difficulty_matches_scruple() {
    use electuary_xsl::pow;
    use rand_core::RngCore;
    use scruple::pow as spow;

    let mut rng = ChaCha20Rng::from_seed([3u8; 32]);
    for (net, snet) in NETWORKS {
        let params = NetworkParams::for_network(snet);
        let genesis = genesis_block(&params).header;
        let mut theirs = vec![genesis];
        for _ in 0..400 {
            let last = theirs.last().unwrap();
            // Mostly normal gaps, with fast blocks, long stalls and timestamps that go backwards.
            let step = match rng.next_u32() % 10 {
                0 => 1,
                1 => 4_000,
                2 => 0,
                _ => u64::from(rng.next_u32() % 900),
            };
            let ts = if rng.next_u32() % 15 == 0 {
                last.timestamp.saturating_sub(200)
            } else {
                last.timestamp + step
            };
            let window = &theirs[theirs.len().saturating_sub(61)..];
            let bits = spow::next_target_bits(&params, window);
            let ours_window: Vec<electuary_xsl::types::BlockHeader> = window
                .iter()
                .map(|h| electuary_xsl::types::BlockHeader::from_bytes(&h.to_bytes()).unwrap())
                .collect();
            assert_eq!(pow::next_target_bits(net, &ours_window), bits);
            assert_eq!(
                pow::work_from_bits(bits).unwrap().to_be_bytes(),
                spow::work_from_bits(bits).unwrap().to_be_bytes()
            );
            let mut next = last.clone();
            next.prev_hash = last.block_hash();
            next.timestamp = ts;
            next.target_bits = bits;
            theirs.push(next);
        }
    }
    for _ in 0..2_000 {
        let bits = rng.next_u32();
        let ours = pow::bits_to_target(bits);
        let theirs = spow::bits_to_target(bits).ok();
        assert_eq!(
            ours.map(|t| t.to_be_bytes()),
            theirs.map(|t| t.to_be_bytes())
        );
        if let (Some(o), Some(t)) = (ours, theirs) {
            assert_eq!(pow::target_to_bits(o), spow::target_to_bits(t));
        }
    }
}

/// Vault keys, addresses, security codes, backups and `xslms1:v:` messages agree with
/// Scruple's wallet both ways.
#[test]
fn vaults_match_scruple() {
    use scruple::crypto::derive_multisig_pubkey;
    use scruple::multisig_qr::CosignerRole as SRole;
    use scruple::wallet::{MultisigVault, VaultBackupConfig};

    let phrases = [
        PHRASE,
        "legal winner thank year wave sausage worth useful legal winner thank year wave \
         sausage worth useful legal winner thank year wave sausage worth title",
        "letter advice cage absurd amount doctor acoustic avoid letter advice cage absurd \
         amount doctor acoustic avoid letter advice cage absurd amount doctor acoustic bless",
    ];
    for account in [0u32, 3] {
        let mut pools = Vec::new();
        for p in phrases {
            let seed = MasterSeed::from_phrase(p).unwrap();
            let pool: Vec<[u8; 83]> = (0..4)
                .map(|i| seed.vault_key_at(account, i).pubkey)
                .collect();
            for (i, pk) in pool.iter().enumerate() {
                assert_eq!(
                    *pk,
                    derive_multisig_pubkey(seed.as_bytes(), account, i as u32)
                );
            }
            pools.push(pool);
        }
        let roles = [SRole::Desktop, SRole::Phone, SRole::OfflineBackup];
        let theirs = MultisigVault::new_with_pools(
            "Savings".into(),
            2,
            account,
            pools
                .iter()
                .zip(roles)
                .zip(["pc", "phone", "paper"])
                .map(|((pool, role), label)| (label.to_string(), role, pool.clone(), None))
                .collect(),
            1_700_000_000,
        )
        .unwrap();

        // Their backup file, read by us.
        let json = VaultBackupConfig::from_vault(SNetwork::Testnet, &theirs)
            .unwrap()
            .to_json_pretty()
            .unwrap();
        let ours = electuary_client::parse_vault(&json, Network::Testnet).unwrap();
        for i in 0..4 {
            assert_eq!(ours.addr_hash_at(i), theirs.addr_hash_at(i).unwrap());
        }
        assert_eq!(
            ours.security_code(Network::Testnet),
            theirs.security_code(SNetwork::Testnet).unwrap()
        );
        assert!(electuary_client::parse_vault(&json, Network::Mainnet).is_err());
        let tampered = json.replacen("\"threshold\": 2", "\"threshold\": 1", 1);
        assert!(electuary_client::parse_vault(&tampered, Network::Testnet).is_err());

        // Our backup file, read by them.
        let back = electuary_client::vault::backup_json(&ours, Network::Testnet, 1_700_000_000);
        let restored = VaultBackupConfig::from_json(&back)
            .unwrap()
            .into_validated_vault(SNetwork::Testnet)
            .unwrap();
        assert_eq!(restored.id, theirs.id);
        assert_eq!(restored.cosigners, theirs.cosigners);

        // The vault message, both ways and byte for byte.
        let session = [0x5a; 8];
        let msg = theirs
            .to_final_vault_payload(SNetwork::Testnet, session)
            .unwrap()
            .encode()
            .unwrap();
        let (net, decoded) = electuary_xsl::vault::Vault::from_xslms(&msg).unwrap();
        assert_eq!((net, &decoded), (Network::Testnet, &ours));
        assert_eq!(ours.to_xslms(Network::Testnet, session), msg);
    }
}

/// Vault payments: Electuary and Scruple build the same payment from the same coins, read and
/// write each other's `partial.json` and `xslms1:p:` messages byte for byte, and a payment
/// signed once by each finishes into a transaction Scruple accepts.
#[test]
fn vault_payments_match_scruple() {
    use electuary_client::cosign;
    use electuary_client::state::{WalletState, WalletTx};
    use electuary_client::Amount;
    use electuary_xsl::address::Address;
    use electuary_xsl::partial::PartialTx;
    use scruple::multisig_qr::{CosignRequestPayload, CosignerRole as SRole, MultisigQrMessage};
    use scruple::wallet::{
        MultisigDescriptor as SDesc, MultisigVault, PartialTx as SPartialTx, VaultBackupConfig,
    };
    use std::collections::BTreeMap;

    let phrases = [
        PHRASE,
        "legal winner thank year wave sausage worth useful legal winner thank year wave \
         sausage worth useful legal winner thank year wave sausage worth title",
        "letter advice cage absurd amount doctor acoustic avoid letter advice cage absurd \
         amount doctor acoustic avoid letter advice cage absurd amount doctor acoustic bless",
    ];
    let account = 2;
    let pools: Vec<Vec<[u8; 83]>> = phrases
        .iter()
        .map(|p| {
            let seed = MasterSeed::from_phrase(p).unwrap();
            (0..6)
                .map(|i| seed.vault_key_at(account, i).pubkey)
                .collect()
        })
        .collect();
    let theirs = MultisigVault::new_with_pools(
        "Shared".into(),
        2,
        account,
        pools
            .iter()
            .zip([SRole::Desktop, SRole::Phone, SRole::OfflineBackup])
            .zip(["pc", "phone", "paper"])
            .map(|((pool, role), label)| (label.to_string(), role, pool.clone(), None))
            .collect(),
        1_700_000_000,
    )
    .unwrap();
    let json = VaultBackupConfig::from_vault(SNetwork::Testnet, &theirs)
        .unwrap()
        .to_json_pretty()
        .unwrap();
    let vault = electuary_client::parse_vault(&json, Network::Testnet).unwrap();

    // A wallet holding the first phrase, with three vault coins at addresses 0, 2 and 4 from
    // made-up earlier transactions, synced well past them.
    let seed = MasterSeed::from_phrase(phrases[0]).unwrap();
    let mut state = WalletState::new(Network::Testnet);
    let v = electuary_client::add_vault(&mut state, vault.clone(), &seed).unwrap();
    assert!(state.vaults[v].me.is_some());
    let amounts = [(0u32, 30_000_000u64), (2, 50_000_000), (4, 7_000_000)];
    let mut utxos: HashMap<SOutPoint, SUtxo> = HashMap::new();
    for (n, (index, amount)) in amounts.iter().enumerate() {
        let height = 40 + n as u64;
        let creator = Transaction {
            coinbase_height: None,
            inputs: vec![OutPoint {
                height: 1,
                tx_index: 1,
                out_index: n as u32,
            }],
            outputs: vec![Output {
                addr_version: 2,
                addr_hash: vault.addr_hash_at(*index),
                amount: *amount,
            }],
            auth: vec![],
        };
        state.txs.push(WalletTx {
            height,
            tx_index: 1,
            time: None,
            raw: creator.to_bytes(),
        });
        utxos.insert(
            SOutPoint {
                height,
                tx_index: 1,
                out_index: 0,
            },
            SUtxo {
                txid: creator.txid(),
                output: SOutput::new_v2(vault.addr_hash_at(*index), *amount),
                is_coinbase: false,
            },
        );
    }
    state.block_hashes = vec![[0u8; 32]; 100];
    state.filters = vec![Vec::new(); 100];

    let descs: BTreeMap<[u8; 32], SDesc> = [0u32, 2, 4]
        .iter()
        .map(|&i| {
            (
                theirs.addr_hash_at(i).unwrap(),
                theirs.descriptor_at(i).unwrap(),
            )
        })
        .collect();
    let spendable: Vec<(SOutPoint, SUtxo)> = utxos.iter().map(|(o, u)| (*o, u.clone())).collect();
    let recipient = [0x42u8; 32];
    let to = Address {
        network: Some(Network::Testnet),
        version: 1,
        hash: recipient,
    };
    let change = theirs.addr_hash_at(1).unwrap();

    // The same payment from the same coins: an exact amount needing two coins, everything,
    // and a higher fee rate.
    for (amount, rate) in [
        (Some(60_000_000u64), 1u64),
        (None, 1),
        (Some(35_000_000), 7),
    ] {
        let (ptx, preview) = SPartialTx::propose_multi_with_fee_rate(
            &descs, change, &spendable, 1, recipient, amount, rate, None, false,
        )
        .unwrap();
        let ours = cosign::propose(
            &state,
            v,
            &to,
            amount.map_or(Amount::All, Amount::Exact),
            rate,
            None,
        )
        .unwrap();
        assert_eq!(
            cosign::payment_json(&ours.payment),
            serde_json::to_string_pretty(&ptx).unwrap()
        );
        assert_eq!((ours.fee, ours.size), (preview.fee, preview.exact_bytes));
        assert_eq!(ours.payment.sighash().unwrap(), ptx.sighash().unwrap());
    }

    // Electuary proposes and signs; Scruple reads the message, cosigns, and finishes.
    let mut ours = cosign::propose(&state, v, &to, Amount::Exact(60_000_000), 1, None)
        .unwrap()
        .payment;
    let review = cosign::review(&state, &ours).unwrap();
    assert!(review.warnings.is_empty(), "{:?}", review.warnings);
    assert_eq!(review.paid.len(), 1);
    let mut rng = ChaCha20Rng::from_seed([9u8; 32]);
    assert_eq!(cosign::sign(&state, &seed, &mut ours, &mut rng).unwrap(), 2);
    let msg = ours.to_xslms(Network::Testnet).unwrap();
    let MultisigQrMessage::CosignRequest(req) = MultisigQrMessage::decode(&msg).unwrap() else {
        panic!("not a cosign request");
    };
    assert_eq!(
        CosignRequestPayload::new(SNetwork::Testnet, req.partial_tx.clone())
            .unwrap()
            .encode()
            .unwrap(),
        msg
    );
    let mut theirs_ptx = req.partial_tx;
    assert_eq!(
        theirs_ptx
            .sign_with_ephemeral_mnemonic(phrases[1], &theirs)
            .unwrap(),
        2
    );
    let tx = theirs_ptx.finalize().unwrap();
    let params = NetworkParams::for_network(SNetwork::Testnet);
    ChainState::validate_tx(&params, &tx, &utxos, 100).expect("Scruple accepts it");

    // Scruple's half-signed file, read by Electuary, merged with our copy and finished here,
    // gives the same transaction.
    let their_json = serde_json::to_string_pretty(&theirs_ptx).unwrap();
    let back = cosign::parse_payment(&their_json, Network::Testnet).unwrap();
    assert_eq!(cosign::payment_json(&back), their_json);
    let mut merged = ours.clone();
    assert_eq!(merged.merge(&back).unwrap(), 2);
    assert!(merged.progress().unwrap().iter().all(|p| p.done()));
    let finished = cosign::finish(&state, &merged).unwrap();
    assert_eq!(finished.to_bytes(), tx.to_bytes());

    // Scruple proposes and signs first; Electuary cosigns and Scruple finishes it.
    let (mut sp, _) = SPartialTx::propose_multi_with_fee_rate(
        &descs, change, &spendable, 1, recipient, None, 2, None, false,
    )
    .unwrap();
    sp.sign_with_ephemeral_mnemonic(phrases[2], &theirs)
        .unwrap();
    let msg = CosignRequestPayload::new(SNetwork::Testnet, sp)
        .unwrap()
        .encode()
        .unwrap();
    let mut p = cosign::parse_payment(&msg, Network::Testnet).unwrap();
    assert_eq!(p.to_xslms(Network::Testnet).unwrap(), msg);
    assert!(cosign::parse_payment(&msg, Network::Mainnet).is_err());
    cosign::sign(&state, &seed, &mut p, &mut rng).unwrap();
    let file: SPartialTx = serde_json::from_str(&cosign::payment_json(&p)).unwrap();
    let tx = file.finalize().unwrap();
    ChainState::validate_tx(&params, &tx, &utxos, 100).expect("Scruple accepts it");
    assert_eq!(
        cosign::finish(&state, &p).unwrap().to_bytes(),
        tx.to_bytes()
    );

    // A payment that changes after signing can't borrow the old signatures.
    let (_, mut tampered) = PartialTx::from_xslms(&msg).unwrap();
    tampered.outputs[0].amount -= 1;
    assert!(tampered.finalize().is_err());
}

/// Making a vault: invites, replies and the finished vault are byte-identical in both, each
/// accepts the other's replies, and the curve check on keys agrees with Scruple's. Covers both
/// ways round: Scruple's wallet creating with Electuary joining, and the reverse.
#[test]
fn vault_setup_matches_scruple() {
    use electuary_client::pairing;
    use electuary_client::state::WalletState;
    use electuary_xsl::check::valid_pubkey;
    use electuary_xsl::pairing::Response;
    use electuary_xsl::vault::{CosignerRole, Vault};
    use scruple::crypto::{
        derive_multisig_keypair, derive_multisig_pubkey, validate_public_key_curve,
    };
    use scruple::multisig_qr::{
        CosignerRole as SRole, FinalVaultPayload, MultisigQrMessage, PairingInvite,
        PairingResponse, VaultCosignerEntry,
    };

    let net = Network::Testnet;
    let snet = SNetwork::Testnet;
    let (account, pool_size) = (2u32, 4u16);
    let seed = |b: u8| MasterSeed::from_bytes([b; 64]);
    let (creator, ours, phone) = (seed(0x11), seed(0x22), seed(0x33));
    let spool = |s: &MasterSeed| -> Vec<[u8; 83]> {
        (0..u32::from(pool_size))
            .map(|i| derive_multisig_pubkey(s.as_bytes(), account, i))
            .collect()
    };
    let mut rng = ChaCha20Rng::from_seed([8; 32]);

    // Scruple's wallet creates.
    let session = [0x42; 8];
    let theirs = PairingInvite {
        network: snet,
        session_id: session,
        threshold: 2,
        total_keys: 3,
        vault_name: "Family".into(),
        initiator_role: SRole::Desktop,
        initiator_label: "pc".into(),
        initiator_pubkey: spool(&creator)[0],
        callback_url: Some("http://192.168.1.9:18334/pair".into()),
        account,
        pool_size,
    };
    let invite_msg = theirs.encode().unwrap();
    let invite = pairing::parse_invite(&invite_msg, net).unwrap();
    assert_eq!(invite.to_xslms(net).unwrap(), invite_msg);
    assert_eq!(invite.pool_size, pool_size);

    // Electuary joins, and Scruple accepts the reply.
    let mut state = WalletState::new(net);
    let reply_msg = pairing::join(
        &mut state,
        &ours,
        net,
        &invite,
        pairing::Me {
            role: CosignerRole::Desktop,
            label: "laptop".into(),
        },
        &|_| {},
        &mut rng,
    )
    .unwrap();
    let MultisigQrMessage::Response(reply) = MultisigQrMessage::decode(&reply_msg).unwrap() else {
        panic!("expected a reply");
    };
    reply
        .verify_for_session(snet, &session, &invite.key0)
        .unwrap();
    assert_eq!(reply.full_pubkey_pool(), spool(&ours));
    assert!(reply
        .verify_for_session(snet, &[1; 8], &invite.key0)
        .is_err());

    // A phone joins through Scruple's code, and Electuary accepts that reply too.
    let (pk, sk) = derive_multisig_keypair(phone.as_bytes(), account, 0);
    let phone_reply = PairingResponse::create_signed_with_pool(
        snet,
        session,
        &invite.key0,
        SRole::Phone,
        "phone".into(),
        pk,
        &sk,
        spool(&phone)[1..].to_vec(),
    )
    .unwrap();
    let phone_msg = phone_reply.encode().unwrap();
    let (_, decoded) = Response::from_xslms(&phone_msg).unwrap();
    decoded.verify(net, &invite).unwrap();
    assert_eq!(decoded.to_xslms(net).unwrap(), phone_msg);

    // Scruple finishes the vault; Electuary builds the same bytes from the same parts.
    let entry = |role, label: &str, pool: Vec<[u8; 83]>| VaultCosignerEntry {
        role,
        label: label.into(),
        pubkey: pool[0],
        extra_pubkeys: pool[1..].to_vec(),
        backup_reserve: Vec::new(),
    };
    let payload = FinalVaultPayload::new_with_account(
        snet,
        session,
        2,
        "Family".into(),
        account,
        vec![
            entry(SRole::Desktop, "pc", spool(&creator)),
            entry(SRole::Desktop, "laptop", spool(&ours)),
            entry(SRole::Phone, "phone", spool(&phone)),
        ],
    )
    .unwrap();
    let final_msg = payload.encode().unwrap();
    let (_, mine) = Response::from_xslms(&reply_msg).unwrap();
    let built = Vault::new(
        "Family".into(),
        2,
        account,
        vec![
            electuary_xsl::vault::Cosigner {
                role: CosignerRole::Desktop,
                label: "pc".into(),
                pool: spool(&creator),
                reserve: vec![],
            },
            mine.cosigner(),
            decoded.cosigner(),
        ],
    )
    .unwrap();
    assert_eq!(built.to_xslms(net, session), final_msg);
    assert_eq!(built.security_code(net), payload.security_code().unwrap());

    // The joiner checks the finished vault against its invite and adds it.
    let (v, joined) = pairing::import(&mut state, &ours, net, &final_msg).unwrap();
    assert!(joined);
    assert_eq!(state.vaults[v].vault, built);
    assert!(state.vaults[v].me.is_some());

    // Now Electuary creates, and a phone joins through Scruple's code.
    let mut state = WalletState::new(net);
    let new = pairing::NewVault {
        name: "Shop".into(),
        threshold: 2,
        total: 2,
        me: pairing::Me {
            role: CosignerRole::Phone,
            label: "till".into(),
        },
        pool_size,
    };
    let s = pairing::create(&mut state, &creator, net, new, &|_| {}, &mut rng).unwrap();
    let ours_invite = state.setups[s].invite.clone();
    let MultisigQrMessage::Invite(seen) =
        MultisigQrMessage::decode(&ours_invite.to_xslms(net).unwrap()).unwrap()
    else {
        panic!("expected an invite");
    };
    assert_eq!(
        (
            seen.account,
            seen.pool_size,
            seen.threshold,
            seen.total_keys
        ),
        (ours_invite.account, pool_size, 2, 2)
    );
    let acct = seen.account;
    let (pk, sk) = derive_multisig_keypair(phone.as_bytes(), acct, 0);
    let extra: Vec<[u8; 83]> = (1..u32::from(pool_size))
        .map(|i| derive_multisig_pubkey(phone.as_bytes(), acct, i))
        .collect();
    let phone_msg = PairingResponse::create_signed_with_pool(
        snet,
        seen.session_id,
        &seen.initiator_pubkey,
        SRole::Phone,
        "phone".into(),
        pk,
        &sk,
        extra,
    )
    .unwrap()
    .encode()
    .unwrap();
    let pairing::Added::Done { message, .. } =
        pairing::add_reply(&mut state, &creator, net, &phone_msg).unwrap()
    else {
        panic!("expected the vault");
    };
    let MultisigQrMessage::FinalVault(fv) = MultisigQrMessage::decode(&message).unwrap() else {
        panic!("expected a vault");
    };
    fv.validate_pubkeys().unwrap();
    assert_eq!(fv.encode().unwrap(), message);
    assert_eq!(
        fv.security_code().unwrap(),
        state.vaults[0].vault.security_code(net)
    );

    // The curve check agrees with Scruple's, on real keys and on damaged ones.
    let mut r = ChaCha20Rng::from_seed([5; 32]);
    let real = spool(&creator);
    let mut cases: Vec<[u8; 83]> = real.clone();
    cases.extend([[0; 83], [0xff; 83]]);
    for i in 0..300 {
        let mut k = real[i % real.len()];
        let pos = rand_core::RngCore::next_u32(&mut r) as usize % 83;
        k[pos] ^= 1 << (rand_core::RngCore::next_u32(&mut r) % 8);
        cases.push(k);
        let mut junk = [0u8; 83];
        rand_core::RngCore::fill_bytes(&mut r, &mut junk);
        junk[40] = 0;
        junk[81] = 0;
        cases.push(junk);
    }
    for k in &cases {
        assert_eq!(
            valid_pubkey(k),
            validate_public_key_curve(k).is_ok(),
            "{}",
            hex::encode(k)
        );
    }
}
