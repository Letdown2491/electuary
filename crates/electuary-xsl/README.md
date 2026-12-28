# electuary-xsl

Scruple's data formats, hashing and signing, for wallets, including multisig vaults, the invites and replies that make them, and the payments their cosigners pass between them. It needs no node and no RandomX, so it builds for WebAssembly, and its output is checked byte for byte against the `scruple` crate.

A reply to a vault invite comes in three versions. `Response::from_xslms` reads them all, and `Response::new` makes the first two, which every wallet can read. In version 3, `named` is true and the proof also covers the cosigner's name and kind of device; in the older ones it covers only their keys, so don't rely on the name.

`MasterSeed::from_typed` reads a recovery phrase, or a SIP-0003 sub-seed code (`xslsubA...`), which gives a second device its own wallet. The crate reads these codes but doesn't make them.

Most apps want [`electuary-client`](https://crates.io/crates/electuary-client), which builds on this crate.

Electuary is independent of the Scruple developers. It hasn't been audited yet, so keep amounts small. See the [project page](https://github.com/Letdown2491/electuary) and [electuary.xyz](https://electuary.xyz). MIT license.
