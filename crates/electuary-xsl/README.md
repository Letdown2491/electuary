# electuary-xsl

Scruple's data formats, hashing and signing, for wallets, including multisig vaults, the invites and replies that make them, and the payments their cosigners pass between them. It needs no node and no RandomX, so it builds for WebAssembly, and its output is checked byte for byte against the `scruple` crate.

Most apps want [`electuary-client`](https://crates.io/crates/electuary-client), which builds on this crate.

Electuary is independent of the Scruple developers. It hasn't been audited yet, so keep amounts small. See the [project page](https://github.com/Letdown2491/electuary) and [electuary.xyz](https://electuary.xyz). MIT licence.
