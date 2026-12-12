# electuary-server

The `electuary` wallet server for Scruple. It runs beside a full Scruple node and serves block filters, blocks and one shared live stream, so wallets can follow the chain without telling it which addresses they own.

Install it with `cargo install electuary-server`, or use a [prebuilt release](https://github.com/Letdown2491/electuary/releases). The [server guide](https://github.com/Letdown2491/electuary/blob/main/docs/running-a-server.md) covers setup with systemd and Caddy, or Docker Compose.

Electuary is independent of the Scruple developers. It hasn't been audited yet, so keep amounts small. See the [project page](https://github.com/Letdown2491/electuary) and [electuary.xyz](https://electuary.xyz). MIT licence.
