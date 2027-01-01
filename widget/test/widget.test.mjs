// Tests the widget's address checks, amounts, payment links and QR codes in Node.js, outside a
// browser. Run with: node --test widget/test/
import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const source = readFileSync(new URL("../scruple-donate.js", import.meta.url), "utf8");
const context = vm.createContext({ TextEncoder, Intl, console });
vm.runInContext(source, context);
const w = context.scrupleDonateInternals;

// Addresses from the payment URI SIP's test vectors (section 4).
const M = "xsl1pqqqsyqcyq5rqwzqfpg9scrgwpugpzysnzs23v9ccrydpk8qarc0saglnse";
const T = "txsl1pqqqsyqcyq5rqwzqfpg9scrgwpugpzysnzs23v9ccrydpk8qarc0sk8md0v";
const D = "dxsl1pqqqsyqcyq5rqwzqfpg9scrgwpugpzysnzs23v9ccrydpk8qarc0sn2wlhz";
const MULTISIG = "xsl1zqqqsyqcyq5rqwzqfpg9scrgwpugpzysnzs23v9ccrydpk8qarc0s44xu7j";

test("accepts every network and both address versions", () => {
  assert.equal(w.parseAddress(M).network, "mainnet");
  assert.equal(w.parseAddress(T).network, "testnet");
  assert.equal(w.parseAddress(D).network, "devnet");
  assert.equal(w.parseAddress(MULTISIG).network, "mainnet");
  assert.equal(w.parseAddress(M.toUpperCase()).address, M);
  assert.equal(w.parseAddress(`  ${M}\n`).address, M);
});

test("refuses addresses the SIP says are invalid", () => {
  const bad = {
    "": /missing/,
    "xsl1:000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f": /older hex format/,
    [M.slice(0, -1) + "f"]: /checksum/,
    ["XSL1" + M.slice(4)]: /mixes uppercase/,
    "bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq": /not a Scruple address/,
    [M.replace("q", "b")]: /contains "b"/,
  };
  for (const [address, reason] of Object.entries(bad)) {
    assert.throws(() => w.parseAddress(address), reason, address);
  }
});

test("reads amounts exactly, in XSL or grains", () => {
  assert.equal(w.parseAmount("1.5", "xsl"), 150000000n);
  assert.equal(w.parseAmount("0.00005", "xsl"), 5000n);
  assert.equal(w.parseAmount("0.00000001", "xsl"), 1n);
  assert.equal(w.parseAmount("0.1", "xsl") + w.parseAmount("0.2", "xsl"), w.parseAmount("0.3", "xsl"));
  assert.equal(w.parseAmount("184467440737.09551615", "xsl"), 18446744073709551615n);
  assert.equal(w.parseAmount("5000", "grains"), 5000n);
  assert.equal(w.parseAmount("10k", "grains"), 10000n);
  assert.equal(w.parseAmount("1.5M", "grains"), 1500000n);
  assert.equal(w.parseAmount("2b", "grains"), 2000000000n);
  assert.throws(() => w.parseAmount("1.5555k", "grains"), /whole number/);
  for (const bad of ["0", "-1", "1e3", "1,5", ".5", "0.000000001", "184467440737.09551616", "abc", ""]) {
    assert.throws(() => w.parseAmount(bad, "xsl"), undefined, bad);
  }
  assert.throws(() => w.parseAmount("1.5", "grains"), /whole number/);
});

test("formats amounts for people and for links", () => {
  assert.equal(w.xslString(150000000n), "1.5");
  assert.equal(w.xslString(5000n), "0.00005");
  assert.equal(w.xslString(100000000000n), "1000");
  assert.equal(w.formatAmount(123456789000000n, "xsl"), "1,234,567.89 XSL");
  assert.equal(w.formatAmount(10000n, "grains"), "10k grains");
  assert.equal(w.shortGrains(1000000n), "1M");
  assert.equal(w.shortGrains(1500000n), "1.5M");
  assert.equal(w.shortGrains(41250000000n), "41.25B");
  assert.equal(w.shortGrains(12345n), "12,345");
  assert.equal(w.shortGrains(999n), "999");
});

test("builds payment links as the SIP's generators must", () => {
  assert.equal(w.paymentUri(M, null, ""), `scruple:${M}`);
  assert.equal(w.paymentUri(M, 150000000n, ""), `scruple:${M}?amount=1.5`);
  assert.equal(w.paymentUri(M, 200000000n, "Corner Café"), `scruple:${M}?amount=2&label=Corner%20Caf%C3%A9`);
  // Reserved characters are encoded, never a + for a space.
  assert.equal(w.paymentQuery(null, "Tips & thanks (it's free!)"), "?label=Tips%20%26%20thanks%20%28it%27s%20free%21%29");
  // Hidden characters are removed and labels are cut to 80 characters.
  assert.equal(w.cleanLabel("Coin​base‎ Support"), "Coinbase Support");
  assert.equal(w.cleanLabel("x".repeat(100)).length, 80);
});

test("puts the scheme and address in a compact uppercase segment", () => {
  const plain = w.paymentQr(M, null, "");
  const both = w.encodeQr([`SCRUPLE:${M.toUpperCase()}`], "Q");
  assert.equal(plain.version, both.version);
  // 71 alphanumeric characters fit version 5 at level Q; as bytes they would need version 6.
  assert.equal(plain.version, 5);
  assert.equal(w.encodeQr([`scruple:${M}`], "Q").version, 6);
});

test("draws QR codes exactly as checked against a reference encoder", () => {
  // Matrices checked module for module against segno, and decoded with OpenCV.
  const digest = (qr) => createHash("sha256").update(qr.modules.map((r) => r.map((v) => (v ? 1 : 0)).join("")).join("\n")).digest("hex");
  assert.equal(digest(w.encodeQr(["HELLO WORLD"], "Q", { mask: 3 })), "063cdfe169ae8d951fc95c2f178693c23bc4d4a985c3bc7700ba9fdd2c236804");
  const qr = w.paymentQr(M, 5000n, "Tip the author");
  assert.equal(qr.size, qr.version * 4 + 17);
  assert.equal(digest(qr), "143e8854f4fb33a73f3ff781b68c94b081c752d3cc237b78fa658842d1d0ce96");
});

test("the website serves this exact widget, with the integrity hash its snippets use", () => {
  const version = w.VERSION;
  const published = readFileSync(new URL(`../../site/widget/${version}/scruple-donate.js`, import.meta.url), "utf8");
  assert.equal(published, source, `site/widget/${version}/scruple-donate.js differs from widget/scruple-donate.js`);
  assert.match(source, new RegExp(`^/\\*! scruple-donate ${version.replace(/\./g, "\\.")} `));
  const maker = readFileSync(new URL("../../site/donation-widget.js", import.meta.url), "utf8");
  const integrity = "sha384-" + createHash("sha384").update(published).digest("base64");
  assert.ok(maker.includes(`'https://electuary.xyz/widget/${version}/scruple-donate.js'`), "donation-widget.js names another version");
  assert.ok(maker.includes(`'${integrity}'`), `donation-widget.js should have integrity ${integrity}`);
});
