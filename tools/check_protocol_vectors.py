#!/usr/bin/env python3
"""Check docs/vectors/protocol-v1.json from scratch.

This is a second, independent implementation of the protocol v1 encodings, written from
docs/protocol-v1.md with only the Python standard library. For every valid vector it encodes the
fields and compares the bytes, and decodes the bytes strictly and compares the fields. Every
invalid vector must fail to decode. It shares no code with electuary-protocol.

Usage: python3 tools/check_protocol_vectors.py [path/to/protocol-v1.json]
"""

import json
import sys
from pathlib import Path

HEADER_LEN = 85
PAGE_SIZE = 100
BUNDLE_SIZE = 1000
FILTER_TYPE_V1 = 0x00
U32_MAX = 2**32 - 1


class Invalid(Exception):
    pass


# ---------------------------------------------------------------------------------------------
# Encoding (section 3).

def varint(v):
    out = bytearray()
    while True:
        byte = v & 0x7F
        v >>= 7
        out.append(byte | (0x80 if v else 0))
        if not v:
            return bytes(out)


def blob(b):
    return varint(len(b)) + b


def x(s):
    return bytes.fromhex(s)


def enc_tip(t):
    return varint(t["height"]) + x(t["block_hash"]) + x(t["filter_header"])


def enc_fees(f):
    return varint(f["minimum"]) + varint(f["normal"]) + varint(f["priority"])


def enc_status(s):
    return x(s["genesis_hash"]) + enc_tip(s["tip"]) + enc_fees(s["fees"])


def enc_entry(e):
    header = x(e["header"])
    assert len(header) == HEADER_LEN
    return header + blob(x(e["filter"]))


def enc_batch(b):
    out = b["batch_id"].to_bytes(8, "little") + bytes([b["form"]])
    if b["form"] == 0:
        return out + varint(len(b["transactions"])) + b"".join(blob(x(t)) for t in b["transactions"])
    return out + varint(b["tx_count"]) + blob(x(b["filter"]))


def enc_alert(a):
    return (varint(a["height"]) + varint(a["tx_index"]) + varint(a["out_index"])
            + x(a["original_txid"]) + x(a["conflicting_txid"]))


KINDS = {"welcome": 1, "block": 2, "reorg": 3, "mempool": 4, "evict": 5, "dsproof": 6,
         "bump": 7, "fees": 8, "dsproof_alert": 9}


def enc_stream(m):
    k = m["kind"]
    if k == "unknown":
        return bytes([m["version"], m["kind_byte"]])
    head = bytes([1, KINDS[k]])
    if k == "welcome":
        return head + enc_status(m["status"])
    if k == "block":
        return head + varint(m["height"]) + enc_entry(m["entry"]) + x(m["filter_header"])
    if k == "reorg":
        return head + varint(m["fork_height"])
    if k == "mempool":
        return head + enc_batch(m["batch"])
    if k == "evict":
        return head + varint(len(m["txids"])) + b"".join(x(t) for t in m["txids"])
    if k in ("dsproof", "bump"):
        return head + x(m["raw"])
    if k == "fees":
        return head + enc_fees(m["fees"])
    if k == "dsproof_alert":
        return head + enc_alert(m["alert"])
    raise ValueError(k)


ENCODERS = {
    "status": enc_status,
    "page": lambda p: varint(p["index"]) + varint(len(p["entries"])) + b"".join(enc_entry(e) for e in p["entries"]),
    "filter_bundle": lambda b: bytes([FILTER_TYPE_V1]) + varint(b["index"]) + b"".join(blob(x(f)) for f in b["filters"]),
    "checkpoints": lambda c: varint(len(c)) + b"".join(x(h) for h in c),
    "filter_header": lambda f: x(f["block_hash"]) + x(f["filter_header"]),
    "tx_list": lambda t: varint(len(t)) + b"".join(blob(x(tx)) for tx in t),
    "mempool": lambda m: varint(len(m)) + b"".join(enc_batch(b) for b in m),
    "dsproofs": lambda a: varint(len(a)) + b"".join(enc_alert(al) for al in a),
    "stream": enc_stream,
}


# ---------------------------------------------------------------------------------------------
# Strict decoding: canonical varints, no truncation, no trailing bytes.

class Reader:
    def __init__(self, data):
        self.data, self.pos = data, 0

    def take(self, n):
        if n > len(self.data) - self.pos:
            raise Invalid("truncated")
        out = self.data[self.pos:self.pos + n]
        self.pos += n
        return out

    def u8(self):
        return self.take(1)[0]

    def varint(self, maximum=2**64 - 1):
        value, shift = 0, 0
        while True:
            byte = self.u8()
            value |= (byte & 0x7F) << shift
            if byte & 0x80 == 0:
                if shift and byte == 0:
                    raise Invalid("non-canonical varint")
                break
            shift += 7
            if shift > 63:
                raise Invalid("varint too long")
        if value >= 2**64 or value > maximum:
            raise Invalid("value out of range")
        return value

    def hash(self):
        return self.take(32).hex()

    def blob(self):
        return self.take(self.varint()).hex()

    def finish(self):
        if self.pos != len(self.data):
            raise Invalid("trailing bytes")


def dec_tip(r):
    return {"height": r.varint(), "block_hash": r.hash(), "filter_header": r.hash()}


def dec_fees(r):
    return {"minimum": r.varint(), "normal": r.varint(), "priority": r.varint()}


def dec_status(r):
    return {"genesis_hash": r.hash(), "tip": dec_tip(r), "fees": dec_fees(r)}


def dec_entry(r):
    return {"header": r.take(HEADER_LEN).hex(), "filter": r.blob()}


def dec_batch(r):
    batch_id = int.from_bytes(r.take(8), "little")
    form = r.u8()
    if form == 0:
        return {"batch_id": batch_id, "form": 0, "transactions": [r.blob() for _ in range(r.varint())]}
    if form == 1:
        return {"batch_id": batch_id, "form": 1, "tx_count": r.varint(), "filter": r.blob()}
    raise Invalid("unknown batch form")


def dec_alert(r):
    return {"height": r.varint(), "tx_index": r.varint(U32_MAX), "out_index": r.varint(U32_MAX),
            "original_txid": r.hash(), "conflicting_txid": r.hash()}


def dec_list(r, item):
    return [item(r) for _ in range(r.varint())]


def dec_page(r):
    index = r.varint()
    return {"index": index, "entries": [dec_entry(r) for _ in range(r.varint(PAGE_SIZE))]}


def dec_filter_bundle(r):
    if r.u8() != FILTER_TYPE_V1:
        raise Invalid("not a v1 filter bundle")
    return {"index": r.varint(), "filters": [r.blob() for _ in range(BUNDLE_SIZE)]}


def dec_stream(r):
    version, kind = r.u8(), r.u8()
    names = {v: k for k, v in KINDS.items()}
    if version != 1 or kind not in names:
        # Unknown messages are skipped whole, whatever follows.
        r.take(len(r.data) - r.pos)
        return {"kind": "unknown", "version": version, "kind_byte": kind}
    k = names[kind]
    if k == "welcome":
        return {"kind": k, "status": dec_status(r)}
    if k == "block":
        return {"kind": k, "height": r.varint(), "entry": dec_entry(r), "filter_header": r.hash()}
    if k == "reorg":
        return {"kind": k, "fork_height": r.varint()}
    if k == "mempool":
        return {"kind": k, "batch": dec_batch(r)}
    if k == "evict":
        return {"kind": k, "txids": dec_list(r, Reader.hash)}
    if k in ("dsproof", "bump"):
        return {"kind": k, "raw": r.take(len(r.data) - r.pos).hex()}
    if k == "fees":
        return {"kind": k, "fees": dec_fees(r)}
    return {"kind": k, "alert": dec_alert(r)}


DECODERS = {
    "status": dec_status,
    "page": dec_page,
    "filter_bundle": dec_filter_bundle,
    "checkpoints": lambda r: dec_list(r, Reader.hash),
    "filter_header": lambda r: {"block_hash": r.hash(), "filter_header": r.hash()},
    "tx_list": lambda r: dec_list(r, Reader.blob),
    "mempool": lambda r: dec_list(r, dec_batch),
    "dsproofs": lambda r: dec_list(r, dec_alert),
    "stream": dec_stream,
}


def decode(kind, data):
    r = Reader(data)
    value = DECODERS[kind](r)
    r.finish()
    return value


def check(path):
    vectors = json.loads(Path(path).read_text())
    failures = []
    for v in vectors["valid"]:
        data = x(v["hex"])
        encoded = ENCODERS[v["type"]](v["value"])
        # An unknown stream message is only its envelope; its payload is anything.
        unknown = v["type"] == "stream" and v["value"]["kind"] == "unknown"
        ok = data.startswith(encoded) if unknown else encoded == data
        if not ok:
            failures.append(f"{v['name']}: encodes to {encoded.hex()}")
        try:
            decoded = decode(v["type"], data)
            if decoded != v["value"]:
                failures.append(f"{v['name']}: decodes to {decoded}")
        except Invalid as e:
            failures.append(f"{v['name']}: rejected ({e})")
    for v in vectors["invalid"]:
        try:
            decode(v["type"], x(v["hex"]))
            failures.append(f"{v['name']}: accepted, but must be rejected")
        except Invalid:
            pass
    return failures, len(vectors["valid"]), len(vectors["invalid"])


def main():
    path = sys.argv[1] if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent / "docs/vectors/protocol-v1.json"
    failures, valid, invalid = check(path)
    for f in failures:
        print(f"FAIL {f}")
    if failures:
        sys.exit(1)
    print(f"ok: {valid} valid and {invalid} invalid vectors in {path} check out")


if __name__ == "__main__":
    main()
