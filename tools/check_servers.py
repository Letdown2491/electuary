#!/usr/bin/env python3
"""Check site/servers.json before the website lists it.

Every entry needs an https URL and an operator name. Where an entry gives an npub, it must be a
valid one; where it gives a NIP-05 address, that address must resolve to the same key. Addresses
on electuary.xyz are checked against site/.well-known/nostr.json in this checkout, so a pull
request can add both at once. `via` names a company the server's traffic passes through. Exits non-zero on the first problem in each entry, listing them all.
"""

import json
import re
import sys
import urllib.request
from pathlib import Path

SITE = Path(__file__).resolve().parent.parent / "site"
OWN_DOMAIN = "electuary.xyz"
CHARSET = "qpzry9x8gf2tvdw0s3jn54khce6mua7l"


def _polymod(values):
    gen = [0x3B6A57B2, 0x26508E6D, 0x1EA119FA, 0x3D4233DD, 0x2A1462B3]
    chk = 1
    for v in values:
        top = chk >> 25
        chk = (chk & 0x1FFFFFF) << 5 ^ v
        for i in range(5):
            if (top >> i) & 1:
                chk ^= gen[i]
    return chk


def npub_to_hex(npub):
    """Decode an npub to its 32-byte key in hex, or raise ValueError."""
    if npub != npub.lower() or not npub.startswith("npub1"):
        raise ValueError("not an npub")
    hrp, data = npub.rsplit("1", 1)
    try:
        values = [CHARSET.index(c) for c in data]
    except ValueError:
        raise ValueError("invalid character") from None
    expanded = [ord(c) >> 5 for c in hrp] + [0] + [ord(c) & 31 for c in hrp]
    if len(values) < 6 or _polymod(expanded + values) != 1:
        raise ValueError("bad checksum")
    acc = bits = 0
    out = bytearray()
    for v in values[:-6]:
        acc = acc << 5 | v
        bits += 5
        while bits >= 8:
            bits -= 8
            out.append(acc >> bits & 0xFF)
    if bits >= 5 or acc & ((1 << bits) - 1):
        raise ValueError("bad padding")
    if len(out) != 32:
        raise ValueError("wrong key length")
    return out.hex()


def nip05_key(address):
    """The hex key a NIP-05 address points to, or raise ValueError."""
    m = re.fullmatch(r"([a-z0-9._-]+)@([a-z0-9.-]+\.[a-z]+)", address)
    if not m:
        raise ValueError("not a NIP-05 address")
    name, domain = m.groups()
    if domain == OWN_DOMAIN:
        doc = json.loads((SITE / ".well-known" / "nostr.json").read_text())
    else:
        url = f"https://{domain}/.well-known/nostr.json?name={name}"
        req = urllib.request.Request(url, headers={"User-Agent": "electuary-servers-check"})
        with urllib.request.urlopen(req, timeout=15) as resp:
            doc = json.load(resp)
    key = doc.get("names", {}).get(name)
    if not isinstance(key, str):
        raise ValueError(f"{domain} doesn't list the name {name!r}")
    return key.lower()


def check(entry):
    if not isinstance(entry, dict):
        return "not an object"
    url = entry.get("url")
    if not isinstance(url, str) or not re.fullmatch(r"https://[a-z0-9.-]+(:[0-9]+)?/?", url):
        return "url must be https://host"
    if not isinstance(entry.get("operator"), str) or not entry["operator"].strip():
        return "operator name is missing"
    unknown = set(entry) - {"url", "operator", "nip05", "npub", "via"}
    if unknown:
        return "unknown fields: " + ", ".join(sorted(unknown))
    if "via" in entry and not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9 .-]{0,29}", str(entry["via"])):
        return "via must be a short company name"
    key = None
    if "npub" in entry:
        try:
            key = npub_to_hex(entry["npub"])
        except (ValueError, AttributeError) as e:
            return f"npub: {e}"
    if "nip05" in entry:
        if key is None:
            return "nip05 needs an npub beside it"
        try:
            listed = nip05_key(entry["nip05"])
        except Exception as e:  # network, JSON or lookup failure
            return f"nip05: {e}"
        if listed != key:
            return "nip05 points to a different key than the npub"
    return None


def main():
    servers = json.loads((SITE / "servers.json").read_text())
    if not isinstance(servers, list):
        print("servers.json must be a list")
        return 1
    failed = 0
    for entry in servers:
        problem = check(entry)
        where = entry.get("url", "?") if isinstance(entry, dict) else "?"
        print(f"{'FAIL' if problem else 'ok  '} {where}{': ' + problem if problem else ''}")
        failed += problem is not None
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
