#!/usr/bin/env python3
"""Check docs/vectors/filters-v1.json from scratch.

This is the second, independent implementation of filters v1. It uses only the Python standard
library: its own BLAKE3, its own decoder for Scruple blocks, and its own Golomb-coded sets. For
every block it decodes the raw bytes, recomputes the Merkle root and block hash, extracts the
filter set, builds the filter and walks the filter-header chain, and compares each value with the
file. It shares no code with the `scruple` crate or `electuary-xsl`.

Usage: python3 tools/check_filter_vectors.py [path/to/filters-v1.json]
"""

import json
import sys
from pathlib import Path

# ---------------------------------------------------------------------------------------------
# BLAKE3 (hash and keyed_hash, 32-byte output), following the BLAKE3 paper's reference design.

IV = (0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A, 0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19)
PERM = (2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8)
CHUNK_START, CHUNK_END, PARENT, ROOT, KEYED_HASH = 1, 2, 4, 8, 16
BLOCK_LEN, CHUNK_LEN = 64, 1024
MASK = 0xFFFFFFFF


def _rotr(x, n):
    return ((x >> n) | (x << (32 - n))) & MASK


def _g(s, a, b, c, d, mx, my):
    s[a] = (s[a] + s[b] + mx) & MASK
    s[d] = _rotr(s[d] ^ s[a], 16)
    s[c] = (s[c] + s[d]) & MASK
    s[b] = _rotr(s[b] ^ s[c], 12)
    s[a] = (s[a] + s[b] + my) & MASK
    s[d] = _rotr(s[d] ^ s[a], 8)
    s[c] = (s[c] + s[d]) & MASK
    s[b] = _rotr(s[b] ^ s[c], 7)


def _compress(cv, block, counter, block_len, flags):
    m = [int.from_bytes(block[4 * i:4 * i + 4], "little") for i in range(16)]
    s = list(cv) + list(IV[:4]) + [counter & MASK, (counter >> 32) & MASK, block_len, flags]
    for rnd in range(7):
        _g(s, 0, 4, 8, 12, m[0], m[1])
        _g(s, 1, 5, 9, 13, m[2], m[3])
        _g(s, 2, 6, 10, 14, m[4], m[5])
        _g(s, 3, 7, 11, 15, m[6], m[7])
        _g(s, 0, 5, 10, 15, m[8], m[9])
        _g(s, 1, 6, 11, 12, m[10], m[11])
        _g(s, 2, 7, 8, 13, m[12], m[13])
        _g(s, 3, 4, 9, 14, m[14], m[15])
        if rnd < 6:
            m = [m[i] for i in PERM]
    return [s[i] ^ s[i + 8] for i in range(8)]


def _chunk_output(cv, chunk, counter, flags):
    """Compress every block of a chunk but the last; return the last block's inputs."""
    blocks = [chunk[i:i + BLOCK_LEN] for i in range(0, len(chunk), BLOCK_LEN)] or [b""]
    for i, blk in enumerate(blocks[:-1]):
        cv = _compress(cv, blk, counter, BLOCK_LEN, flags | (CHUNK_START if i == 0 else 0))
    last = blocks[-1]
    last_flags = flags | CHUNK_END | (CHUNK_START if len(blocks) == 1 else 0)
    return (cv, last.ljust(BLOCK_LEN, b"\0"), counter, len(last), last_flags)


def _cv_bytes(words):
    return b"".join(w.to_bytes(4, "little") for w in words)


def _blake3(data, key_words, flags):
    chunks = [data[i:i + CHUNK_LEN] for i in range(0, len(data), CHUNK_LEN)] or [b""]
    outputs = [_chunk_output(key_words, c, i, flags) for i, c in enumerate(chunks)]
    if len(outputs) == 1:
        cv, blk, ctr, blen, fl = outputs[0]
        return _cv_bytes(_compress(cv, blk, ctr, blen, fl | ROOT))
    cvs = [_compress(*o) for o in outputs]
    # The tree is left-full: the left subtree of every parent holds the largest power of two
    # number of chunks that leaves at least one chunk on the right.
    def subtree(lo, hi):
        if hi - lo == 1:
            return cvs[lo]
        split = 1 << ((hi - lo - 1).bit_length() - 1)
        return parent(subtree(lo, lo + split), subtree(lo + split, hi), 0)

    def parent(left, right, extra):
        return _compress(key_words, _cv_bytes(left) + _cv_bytes(right), 0, BLOCK_LEN, flags | PARENT | extra)

    n = len(cvs)
    split = 1 << ((n - 1).bit_length() - 1)
    return _cv_bytes(parent(subtree(0, split), subtree(split, n), ROOT))


def blake3(data):
    return _blake3(bytes(data), IV, 0)


def blake3_keyed(key, data):
    assert len(key) == 32
    words = [int.from_bytes(key[4 * i:4 * i + 4], "little") for i in range(8)]
    return _blake3(bytes(data), words, KEYED_HASH)


def blake3_domain(domain, data):
    return blake3(domain + data)


# ---------------------------------------------------------------------------------------------
# Scruple's canonical codec and block format.

class Reader:
    def __init__(self, data):
        self.data, self.pos = data, 0

    def take(self, n):
        if self.pos + n > len(self.data):
            raise ValueError("unexpected end of input")
        out = self.data[self.pos:self.pos + n]
        self.pos += n
        return out

    def u8(self):
        return self.take(1)[0]

    def u_le(self, n):
        return int.from_bytes(self.take(n), "little")

    def varint(self):
        value, shift = 0, 0
        while True:
            byte = self.u8()
            if shift > 0 and byte == 0:
                raise ValueError("non-canonical varint")
            value |= (byte & 0x7F) << shift
            if not byte & 0x80:
                break
            shift += 7
        if value >= 1 << 64:
            raise ValueError("varint overflow")
        return value


def varint(v):
    out = bytearray()
    while True:
        byte = v & 0x7F
        v >>= 7
        out.append(byte | (0x80 if v else 0))
        if not v:
            return bytes(out)


PK_LEN, SIG_LEN = 83, 176


def read_tx(r):
    """Decode one transaction. Returns (body_bytes, full_bytes, outputs, auths)."""
    start = r.pos
    flag = r.u8()
    if flag == 1:
        r.varint()  # coinbase height
    elif flag == 0:
        for _ in range(r.varint()):
            r.varint(), r.varint(), r.varint()  # height, tx_index, out_index
    else:
        raise ValueError(f"bad tx flag {flag}")
    outputs = []
    for _ in range(r.varint()):
        version, addr_hash, _amount = r.u8(), r.take(32), r.varint()
        outputs.append((version, addr_hash))
    body_end = r.pos
    auths = []
    if flag == 0:
        for _ in range(r.varint()):
            tag = r.u8()
            if tag == 1:
                pubkey = r.take(PK_LEN)
                r.take(SIG_LEN)
                auths.append(blake3_domain(b"scruple-addr-v1", pubkey))
            elif tag == 2:
                threshold, n = r.u8(), r.u8()
                pubkeys = r.take(n * PK_LEN)
                for _ in range(r.u8()):
                    r.u8(), r.take(SIG_LEN)
                auths.append(blake3_domain(b"scruple-addr-v2", bytes([threshold, n]) + pubkeys))
            else:
                raise ValueError(f"bad auth tag {tag}")
    return r.data[start:body_end], r.data[start:r.pos], outputs, auths


def merkle_root(leaves):
    level = [blake3_domain(b"scruple-merkle-leaf", leaf) for leaf in leaves]
    if not level:
        return bytes(32)
    while len(level) > 1:
        if len(level) % 2:
            level.append(level[-1])
        level = [blake3_domain(b"scruple-merkle-node", level[i] + level[i + 1]) for i in range(0, len(level), 2)]
    return level[0]


def decode_block(raw):
    r = Reader(raw)
    header = r.take(85)
    txs = [read_tx(r) for _ in range(r.varint())]
    if r.pos != len(raw):
        raise ValueError("trailing bytes after block")
    return header, txs


# ---------------------------------------------------------------------------------------------
# Filters v1.

P, M = 19, 784_931


def hash_to_range(key, element, f):
    return (int.from_bytes(blake3_keyed(key, element)[:8], "little") * f) >> 64


def build_filter(key, elements):
    distinct = sorted(set(elements))
    f = len(distinct) * M
    values = sorted(hash_to_range(key, e, f) for e in distinct)
    bits = []
    last = 0
    for v in values:
        delta, last = v - last, v
        bits += [1] * (delta >> P) + [0]
        bits += [(delta >> i) & 1 for i in range(P - 1, -1, -1)]
    bits += [0] * (-len(bits) % 8)
    stream = bytes(int("".join(map(str, bits[i:i + 8])), 2) for i in range(0, len(bits), 8))
    return varint(len(distinct)) + stream, values


def filter_hash(filter_bytes):
    return blake3_domain(b"scruple-cfilter-v1", filter_bytes)


def filter_header(fhash, prev):
    return blake3_domain(b"scruple-cfheader-v1", fhash + prev)


# ---------------------------------------------------------------------------------------------

def check(path):
    vectors = json.loads(Path(path).read_text())
    params = vectors["parameters"]
    assert (params["P"], params["M"], params["filter_type"]) == (P, M, 0), params
    failures = []

    def expect(name, field, got, want):
        if got != want:
            failures.append(f"{name}: {field} is {got!r}, expected {want!r}")

    assert blake3(b"").hex() == "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"

    prev = bytes(32)
    for i, v in enumerate(vectors["blocks"]):
        name = f"block {v['height']} ({v['name']})"
        expect(name, "height", v["height"], i)
        header, txs = decode_block(bytes.fromhex(v["block"]))
        body_ids = [blake3_domain(b"scruple-txid-v1", body) for body, _, _, _ in txs]
        full_ids = [blake3_domain(b"scruple-wtxid-v1", full) for _, full, _, _ in txs]
        root = blake3_domain(b"scruple-block-root-v1", merkle_root(body_ids) + merkle_root(full_ids))
        expect(name, "merkle root", root.hex(), header[33:65].hex())
        block_hash = blake3_domain(b"scruple-header-v1", header)
        expect(name, "block_hash", block_hash.hex(), v["block_hash"])

        elements = {addr for _, _, outs, _ in txs for _, addr in outs}
        elements |= {addr for _, _, _, auths in txs for addr in auths}
        expect(name, "elements", sorted(e.hex() for e in elements), v["elements"])

        fbytes, values = build_filter(block_hash, elements)
        expect(name, "values", values, v["values"])
        expect(name, "filter", fbytes.hex(), v["filter"])
        fhash = filter_hash(fbytes)
        expect(name, "filter_hash", fhash.hex(), v["filter_hash"])
        expect(name, "prev_filter_header", prev.hex(), v["prev_filter_header"])
        prev = filter_header(fhash, prev)
        expect(name, "filter_header", prev.hex(), v["filter_header"])

        f = len(elements) * M
        for h in v["not_in_block"]:
            if hash_to_range(block_hash, bytes.fromhex(h), f) in set(values):
                failures.append(f"{name}: {h} should not match")

    for v in vectors["gcs"]:
        name = f"gcs ({v['name']})"
        elements = [bytes.fromhex(e) for e in v["elements"]]
        fbytes, values = build_filter(bytes.fromhex(v["key"]), elements)
        expect(name, "n", len(set(elements)), v["n"])
        expect(name, "values", values, v["values"])
        expect(name, "filter", fbytes.hex(), v["filter"])
        expect(name, "filter_hash", filter_hash(fbytes).hex(), v["filter_hash"])

    for v in vectors["mempool_keys"]:
        key = blake3_domain(b"scruple-mfilter-v1", v["batch_id"].to_bytes(8, "little"))
        expect(f"mempool key {v['batch_id']}", "key", key.hex(), v["key"])

    return failures


def main():
    path = sys.argv[1] if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent / "docs/vectors/filters-v1.json"
    failures = check(path)
    for f in failures:
        print(f"FAIL {f}")
    if failures:
        sys.exit(1)
    print(f"ok: every value in {path} checks out")


if __name__ == "__main__":
    main()
