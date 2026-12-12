# electuary-client

A private wallet library for Scruple, for use with Electuary servers. It syncs and checks headers, matches compact block filters on the device, downloads matching blocks alongside decoys, compares servers to catch one that lies, and builds and signs transactions locally. It also makes, joins, watches and cosigns multisig vaults alongside Scruple's own wallets, reading and writing the same invites, replies, `partial.json` files and `xslms1:p:` payments. The server never learns which addresses the wallet owns.

The crate does no file or network I/O of its own: your app implements the two-method `Server` trait with its own HTTP client and stores the wallet state, so it runs natively and in WebAssembly. The [reference wallet](https://github.com/Letdown2491/electuary/tree/main/crates/electuary-wallet) shows a complete app, and [Build on Electuary](https://electuary.xyz/build.html) covers what your app handles, including the protocol's privacy rules for wallets.

Electuary is independent of the Scruple developers. It hasn't been audited yet, so keep amounts small. See the [project page](https://github.com/Letdown2491/electuary) and [electuary.xyz](https://electuary.xyz). MIT licence.
