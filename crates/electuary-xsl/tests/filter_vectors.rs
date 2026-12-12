//! Checks `electuary-xsl`'s filters against `docs/vectors/filters-v1.json`.
//!
//! The vectors were generated from real Scruple blocks and checked by an independent Python
//! implementation (`tools/check_filter_vectors.py`). This test needs neither: it reads the
//! committed file. Taking the filter set out of a raw block is tested once `electuary-xsl` decodes
//! blocks; until then it starts from each block's element list.

use electuary_xsl::filter::{
    build_filter, decode_filter, filter_hash, filter_header, filter_matches_any,
    mempool_filter_key, Hash32, GENESIS_PREV_FILTER_HEADER, M, P,
};
use serde_json::Value;

fn vectors() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/vectors/filters-v1.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).expect("vectors file")).expect("JSON")
}

fn h32(v: &Value) -> Hash32 {
    hex::decode(v.as_str().expect("hex string"))
        .expect("hex")
        .try_into()
        .expect("32 bytes")
}

fn h32s(v: &Value) -> Vec<Hash32> {
    v.as_array().expect("array").iter().map(h32).collect()
}

fn bytes(v: &Value) -> Vec<u8> {
    hex::decode(v.as_str().expect("hex string")).expect("hex")
}

fn u64s(v: &Value) -> Vec<u64> {
    v.as_array()
        .expect("array")
        .iter()
        .map(|x| x.as_u64().expect("u64"))
        .collect()
}

#[test]
fn parameters_match() {
    let v = vectors();
    assert_eq!(v["parameters"]["P"], u64::from(P));
    assert_eq!(v["parameters"]["M"], M);
    assert_eq!(v["parameters"]["filter_type"], 0);
}

#[test]
fn block_filters_and_header_chain() {
    let v = vectors();
    let blocks = v["blocks"].as_array().expect("blocks");
    assert!(!blocks.is_empty());
    let mut prev = GENESIS_PREV_FILTER_HEADER;
    for b in blocks {
        let name = b["name"].as_str().expect("name");
        let key = h32(&b["block_hash"]);
        let elements = h32s(&b["elements"]);
        let filter = build_filter(&key, &elements);
        assert_eq!(filter, bytes(&b["filter"]), "{name}: filter");
        let (n, values) = decode_filter(&filter).expect("decodes");
        assert_eq!(n as usize, elements.len(), "{name}: n");
        assert_eq!(values, u64s(&b["values"]), "{name}: values");

        for e in &elements {
            assert!(filter_matches_any(&key, &filter, &[*e]).unwrap(), "{name}");
        }
        let outsiders = h32s(&b["not_in_block"]);
        assert!(
            !filter_matches_any(&key, &filter, &outsiders).unwrap(),
            "{name}"
        );

        let fhash = filter_hash(&filter);
        assert_eq!(fhash, h32(&b["filter_hash"]), "{name}: filter_hash");
        assert_eq!(prev, h32(&b["prev_filter_header"]), "{name}: prev header");
        prev = filter_header(&fhash, &prev);
        assert_eq!(prev, h32(&b["filter_header"]), "{name}: filter_header");
    }
}

#[test]
fn plain_gcs_cases() {
    let v = vectors();
    for case in v["gcs"].as_array().expect("gcs") {
        let name = case["name"].as_str().expect("name");
        let key = h32(&case["key"]);
        let filter = build_filter(&key, &h32s(&case["elements"]));
        assert_eq!(filter, bytes(&case["filter"]), "{name}: filter");
        let (n, values) = decode_filter(&filter).expect("decodes");
        assert_eq!(n, case["n"].as_u64().expect("n"), "{name}: n");
        assert_eq!(values, u64s(&case["values"]), "{name}: values");
        assert_eq!(
            filter_hash(&filter),
            h32(&case["filter_hash"]),
            "{name}: hash"
        );
    }
}

#[test]
fn mempool_keys() {
    let v = vectors();
    for case in v["mempool_keys"].as_array().expect("mempool_keys") {
        let id = case["batch_id"].as_u64().expect("batch_id");
        assert_eq!(mempool_filter_key(id), h32(&case["key"]), "batch {id}");
    }
}
