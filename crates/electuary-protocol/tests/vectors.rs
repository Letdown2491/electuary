//! Checks the protocol's encoders and decoders against `docs/vectors/protocol-v1.json`.
//!
//! The file is checked from scratch by an independent Python implementation of the spec,
//! `tools/check_protocol_vectors.py`. To regenerate it after a deliberate change to the
//! protocol, run this test with `ELECTUARY_WRITE_VECTORS=1`.

use electuary_protocol::*;
use serde_json::{json, Value};
use xsl_core::params::Network;
use xsl_core::types::OutPoint;

fn path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/vectors/protocol-v1.json")
}

fn h(b: impl AsRef<[u8]>) -> String {
    hex::encode(b)
}

fn hash(n: u8) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = n.wrapping_mul(31).wrapping_add(i as u8);
    }
    out
}

fn status() -> Status {
    Status {
        genesis_hash: Network::Mainnet.genesis_hash(),
        tip: Tip {
            height: 1_926,
            block_hash: hash(1),
            filter_header: hash(2),
        },
        fees: Fees {
            minimum: 1,
            normal: 2,
            priority: 130,
        },
    }
}

fn status_json(s: &Status) -> Value {
    json!({
        "genesis_hash": h(s.genesis_hash),
        "tip": {"height": s.tip.height, "block_hash": h(s.tip.block_hash), "filter_header": h(s.tip.filter_header)},
        "fees": fees_json(&s.fees),
    })
}

fn fees_json(f: &Fees) -> Value {
    json!({"minimum": f.minimum, "normal": f.normal, "priority": f.priority})
}

fn entry(filter: Vec<u8>) -> BlockEntry {
    BlockEntry {
        header: Network::Mainnet.genesis_block().header,
        filter,
    }
}

fn entry_json(e: &BlockEntry) -> Value {
    json!({"header": h(e.header.to_bytes()), "filter": h(&e.filter)})
}

fn batch_json(b: &MempoolBatch) -> Value {
    match &b.body {
        BatchBody::Full(txs) => json!({
            "batch_id": b.batch_id,
            "form": 0,
            "transactions": txs.iter().map(h).collect::<Vec<_>>(),
        }),
        BatchBody::Filter { tx_count, filter } => json!({
            "batch_id": b.batch_id,
            "form": 1,
            "tx_count": tx_count,
            "filter": h(filter),
        }),
    }
}

fn alert() -> DsProofAlert {
    DsProofAlert {
        outpoint: OutPoint {
            height: 1_500,
            tx_index: 3,
            out_index: 200,
        },
        original_txid: hash(7),
        conflicting_txid: hash(8),
    }
}

fn alert_json(a: &DsProofAlert) -> Value {
    json!({
        "height": a.outpoint.height,
        "tx_index": a.outpoint.tx_index,
        "out_index": a.outpoint.out_index,
        "original_txid": h(a.original_txid),
        "conflicting_txid": h(a.conflicting_txid),
    })
}

fn stream_json(m: &StreamMessage) -> Value {
    match m {
        StreamMessage::Welcome(s) => json!({"kind": "welcome", "status": status_json(s)}),
        StreamMessage::Block {
            height,
            entry,
            filter_header,
        } => json!({
            "kind": "block",
            "height": height,
            "entry": entry_json(entry),
            "filter_header": h(filter_header),
        }),
        StreamMessage::Reorg { fork_height } => {
            json!({"kind": "reorg", "fork_height": fork_height})
        }
        StreamMessage::Mempool(b) => json!({"kind": "mempool", "batch": batch_json(b)}),
        StreamMessage::Evict(txids) => {
            json!({"kind": "evict", "txids": txids.iter().map(h).collect::<Vec<_>>()})
        }
        StreamMessage::DsProof(raw) => json!({"kind": "dsproof", "raw": h(raw)}),
        StreamMessage::Bump(raw) => json!({"kind": "bump", "raw": h(raw)}),
        StreamMessage::Fees(f) => json!({"kind": "fees", "fees": fees_json(f)}),
        StreamMessage::DsProofAlert(a) => json!({"kind": "dsproof_alert", "alert": alert_json(a)}),
        StreamMessage::Unknown { version, kind } => {
            json!({"kind": "unknown", "version": version, "kind_byte": kind})
        }
    }
}

/// Every vector, built from the Rust types.
fn build() -> Value {
    let mut valid = Vec::new();
    let mut add = |name: &str, kind: &str, value: Value, bytes: Vec<u8>| {
        valid.push(json!({"name": name, "type": kind, "value": value, "hex": h(bytes)}));
    };

    let s = status();
    add("status", "status", status_json(&s), s.to_bytes());

    let page = Page {
        index: 19,
        entries: vec![entry(vec![]), entry(vec![0x01, 0x8e, 0x40])],
    };
    add(
        "a page with two blocks",
        "page",
        json!({"index": page.index, "entries": page.entries.iter().map(entry_json).collect::<Vec<_>>()}),
        page.to_bytes(),
    );
    let empty = Page {
        index: 0,
        entries: vec![],
    };
    add(
        "an empty page",
        "page",
        json!({"index": 0, "entries": []}),
        empty.to_bytes(),
    );

    let mut filters = vec![vec![]; 1000];
    filters[0] = vec![0x01, 0x22, 0x80];
    filters[999] = vec![0x02, 0xff, 0x01, 0x40];
    add(
        "filter bundle 1, with two filters that aren't empty",
        "filter_bundle",
        json!({"index": 1, "filters": filters.iter().map(h).collect::<Vec<_>>()}),
        encode_filter_bundle(1, &filters),
    );

    let cps = [hash(3), hash(4)];
    add(
        "checkpoints at heights 999 and 1999",
        "checkpoints",
        json!(cps.iter().map(h).collect::<Vec<_>>()),
        encode_checkpoints(&cps),
    );
    add(
        "no checkpoints yet",
        "checkpoints",
        json!([]),
        encode_checkpoints(&[]),
    );
    add(
        "filter header",
        "filter_header",
        json!({"block_hash": h(hash(5)), "filter_header": h(hash(6))}),
        encode_filter_header(&hash(5), &hash(6)),
    );

    let txs = vec![vec![0xaa; 3], vec![0xbb; 200]];
    add(
        "a mempool batch's transactions",
        "tx_list",
        json!(txs.iter().map(h).collect::<Vec<_>>()),
        encode_tx_list(&txs),
    );

    let full = MempoolBatch {
        batch_id: 1_796_421_600_000,
        body: BatchBody::Full(txs.clone()),
    };
    let filtered = MempoolBatch {
        batch_id: 1_796_421_601_500,
        body: BatchBody::Filter {
            tx_count: 140,
            filter: vec![0x05, 0x9c, 0x31, 0x00],
        },
    };
    add(
        "the mempool: a full batch, then a filtered one",
        "mempool",
        json!([batch_json(&full), batch_json(&filtered)]),
        encode_mempool(&[full.clone(), filtered.clone()]),
    );
    add(
        "double-spend alerts",
        "dsproofs",
        json!([alert_json(&alert())]),
        encode_alerts(&[alert()]),
    );

    let messages = [
        StreamMessage::Welcome(s.clone()),
        StreamMessage::Block {
            height: 1_927,
            entry: entry(vec![0x01, 0x8e, 0x40]),
            filter_header: hash(9),
        },
        StreamMessage::Reorg { fork_height: 1_925 },
        StreamMessage::Mempool(full),
        StreamMessage::Mempool(filtered),
        StreamMessage::Evict(vec![hash(10), hash(11)]),
        StreamMessage::DsProof(vec![0x01, 0x02, 0x03]),
        StreamMessage::Bump(vec![0x04, 0x05]),
        StreamMessage::Fees(s.fees),
        StreamMessage::DsProofAlert(alert()),
        StreamMessage::Unknown {
            version: 1,
            kind: 0x7f,
        },
        StreamMessage::Unknown {
            version: 2,
            kind: 0x01,
        },
    ];
    for m in &messages {
        let value = stream_json(m);
        let mut bytes = m.to_bytes();
        if let StreamMessage::Unknown { .. } = m {
            // Wallets skip unknown messages whatever their payload holds.
            bytes.extend_from_slice(&[0xde, 0xad]);
        }
        let name = format!("stream: {}", value["kind"].as_str().unwrap());
        add(&name, "stream", value, bytes);
    }

    // Each must be rejected.
    let mut invalid = Vec::new();
    let mut bad = |name: &str, kind: &str, bytes: Vec<u8>| {
        invalid.push(json!({"name": name, "type": kind, "hex": h(bytes)}));
    };
    let mut long = s.to_bytes();
    long.push(0);
    bad("status with a trailing byte", "status", long);
    let st = s.to_bytes();
    bad("truncated status", "status", st[..st.len() - 1].to_vec());
    // Height 1926 is `86 0f`; `86 8f 00` spells it with a redundant zero group.
    let mut redundant = st[..32].to_vec();
    redundant.extend_from_slice(&[0x86, 0x8f, 0x00]);
    redundant.extend_from_slice(&st[34..]);
    bad("status with a non-canonical height", "status", redundant);
    bad(
        "a page claiming more than 100 blocks",
        "page",
        vec![0x00, 0x65],
    );
    let mut wrong_type = encode_filter_bundle(1, &filters);
    wrong_type[0] = 0x01;
    bad(
        "filter bundle of the wrong filter type",
        "filter_bundle",
        wrong_type,
    );
    bad(
        "filter bundle with 999 filters",
        "filter_bundle",
        encode_filter_bundle(1, &filters[..999]),
    );
    bad(
        "checkpoints whose count runs past the end",
        "checkpoints",
        vec![0x02; 33],
    );
    bad(
        "a transaction list whose length runs past the end",
        "tx_list",
        vec![0x01, 0x05, 0xaa],
    );
    bad(
        "mempool batch of an unknown form",
        "mempool",
        [&[0x01][..], &1u64.to_le_bytes(), &[0x02, 0x00]].concat(),
    );
    bad(
        "alert with an output index above u32",
        "dsproofs",
        [
            &[0x01, 0x01, 0x01][..],
            &[0x80, 0x80, 0x80, 0x80, 0x10],
            &[0u8; 64],
        ]
        .concat(),
    );
    bad(
        "stream block with a trailing byte",
        "stream",
        [messages[1].to_bytes(), vec![0]].concat(),
    );
    bad("empty stream message", "stream", vec![]);

    json!({
        "description": "Test vectors for Electuary light wallet protocol v1 (docs/protocol-v1.md). Each valid vector gives a structure's fields and its encoding; a decoder must turn one into the other exactly. Each invalid vector must be rejected. Hashes, headers, filters and raw transactions are hex; a header is its 85-byte encoding.",
        "valid": valid,
        "invalid": invalid,
    })
}

fn decodes(kind: &str, bytes: &[u8]) -> bool {
    match kind {
        "status" => Status::from_bytes(bytes).is_ok(),
        "page" => Page::from_bytes(bytes).is_ok(),
        "filter_bundle" => decode_filter_bundle(1, bytes).is_ok(),
        "checkpoints" => decode_checkpoints(bytes).is_ok(),
        "filter_header" => decode_filter_header(bytes).is_ok(),
        "tx_list" => decode_tx_list(bytes).is_ok(),
        "mempool" => decode_mempool(bytes).is_ok(),
        "dsproofs" => decode_alerts(bytes).is_ok(),
        "stream" => StreamMessage::from_bytes(bytes).is_ok(),
        other => panic!("unknown vector type {other}"),
    }
}

#[test]
fn vectors_match_the_file() {
    let built = build();
    for v in built["valid"].as_array().unwrap() {
        let bytes = hex::decode(v["hex"].as_str().unwrap()).unwrap();
        assert!(
            decodes(v["type"].as_str().unwrap(), &bytes),
            "{}",
            v["name"]
        );
    }
    for v in built["invalid"].as_array().unwrap() {
        let bytes = hex::decode(v["hex"].as_str().unwrap()).unwrap();
        assert!(
            !decodes(v["type"].as_str().unwrap(), &bytes),
            "{}",
            v["name"]
        );
    }
    let text = serde_json::to_string_pretty(&built).unwrap() + "\n";
    if std::env::var_os("ELECTUARY_WRITE_VECTORS").is_some() {
        std::fs::write(path(), &text).unwrap();
    }
    let file = std::fs::read_to_string(path()).expect("docs/vectors/protocol-v1.json");
    assert!(
        file == text,
        "the protocol vectors changed; if that's deliberate, rerun with ELECTUARY_WRITE_VECTORS=1"
    );
}
