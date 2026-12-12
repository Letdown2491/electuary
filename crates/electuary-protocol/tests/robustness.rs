//! Every protocol decoder fed thousands of damaged inputs must answer with an error or a value,
//! never a panic or a huge allocation. A malicious server can send wallets anything.

use electuary_protocol::*;
use electuary_xsl::params::Network;
use electuary_xsl::types::OutPoint;
use rand_chacha::ChaCha20Rng;
use rand_core::{RngCore, SeedableRng};

fn mutations(seed: &[u8], count: usize, rng_seed: u8) -> Vec<Vec<u8>> {
    let mut rng = ChaCha20Rng::from_seed([rng_seed; 32]);
    (0..count)
        .map(|_| {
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
                    _ => m
                        .splice(pos..pos, [0xff, 0xff, 0xff, 0xff, 0x0f])
                        .for_each(drop),
                }
            }
            m
        })
        .collect()
}

fn entry() -> BlockEntry {
    BlockEntry {
        header: Network::Devnet.genesis_block().header,
        filter: vec![1, 2, 3],
    }
}

fn status() -> Status {
    Status {
        genesis_hash: [1; 32],
        tip: Tip {
            height: 1926,
            block_hash: [2; 32],
            filter_header: [3; 32],
        },
        fees: Fees {
            minimum: 1,
            normal: 2,
            priority: 5,
        },
    }
}

#[test]
fn every_decoder_survives_damage() {
    let batch = MempoolBatch {
        batch_id: 1_796_421_600_000,
        body: BatchBody::Full(vec![vec![9; 10], vec![8; 30]]),
    };
    let alert = DsProofAlert {
        outpoint: OutPoint {
            height: 1_500,
            tx_index: 3,
            out_index: 1,
        },
        original_txid: [7; 32],
        conflicting_txid: [8; 32],
    };
    let messages = [
        StreamMessage::Welcome(status()),
        StreamMessage::Block {
            height: 7,
            entry: entry(),
            filter_header: [4; 32],
        },
        StreamMessage::Reorg { fork_height: 1000 },
        StreamMessage::Mempool(batch.clone()),
        StreamMessage::Evict(vec![[5; 32]]),
        StreamMessage::Bump(vec![3; 20]),
        StreamMessage::Fees(status().fees),
        StreamMessage::DsProofAlert(alert.clone()),
    ];
    for (n, m) in messages.iter().enumerate() {
        for d in mutations(&m.to_bytes(), 1_500, n as u8) {
            let _ = StreamMessage::from_bytes(&d);
        }
    }
    let page = Page {
        index: 3,
        entries: vec![entry(), entry()],
    };
    for d in mutations(&page.to_bytes(), 2_000, 20) {
        let _ = Page::from_bytes(&d);
    }
    for d in mutations(&status().to_bytes(), 2_000, 21) {
        let _ = Status::from_bytes(&d);
    }
    let filters = vec![vec![1u8, 2, 3]; 4];
    for d in mutations(&encode_filter_bundle(2, &filters), 2_000, 22) {
        let _ = decode_filter_bundle(2, &d);
    }
    let headers: Vec<u8> = (0..3).flat_map(|_| entry().header.to_bytes()).collect();
    for d in mutations(&headers, 2_000, 23) {
        let _ = decode_header_bundle(&d);
    }
    for d in mutations(&encode_checkpoints(&[[1; 32], [2; 32]]), 2_000, 24) {
        let _ = decode_checkpoints(&d);
    }
    for d in mutations(&encode_filter_header(&[1; 32], &[2; 32]), 1_000, 25) {
        let _ = decode_filter_header(&d);
    }
    for d in mutations(&encode_tx_list(&[vec![1; 40], vec![2; 3]]), 2_000, 26) {
        let _ = decode_tx_list(&d);
    }
    let filtered = MempoolBatch {
        batch_id: 9,
        body: BatchBody::Filter {
            tx_count: 40,
            filter: vec![0x05, 0xff, 0x10],
        },
    };
    for d in mutations(&encode_mempool(&[batch, filtered]), 3_000, 27) {
        let _ = decode_mempool(&d);
    }
    for d in mutations(&encode_alerts(&[alert.clone(), alert]), 2_000, 28) {
        let _ = decode_alerts(&d);
    }
}
