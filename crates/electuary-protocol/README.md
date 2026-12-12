# electuary-protocol

The message formats of the [Electuary protocol, version 1](https://github.com/Letdown2491/electuary/blob/main/docs/protocol-v1.md): what wallets and Electuary servers send each other. It's shared by the server and wallets, and checked against the protocol's published test vectors.

Most apps want [`electuary-client`](https://crates.io/crates/electuary-client), which builds on this crate.

Electuary is independent of the Scruple developers. It hasn't been audited yet, so keep amounts small. See the [project page](https://github.com/Letdown2491/electuary) and [electuary.xyz](https://electuary.xyz). MIT licence.
