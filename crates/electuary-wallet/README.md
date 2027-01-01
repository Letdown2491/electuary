# electuary-wallet

The reference command-line wallet for Scruple, built on [`electuary-client`](https://crates.io/crates/electuary-client). It never tells servers which addresses it owns, and it makes, joins and cosigns multisig vaults alongside Scruple's own wallets.

Electuary is independent of the Scruple developers. It hasn't been audited yet, so keep amounts small. See the [project page](https://github.com/Letdown2491/electuary) and [electuary.xyz](https://electuary.xyz). MIT license.

## Install it

With a recent stable Rust and a C compiler, on any platform:

```bash
cargo install electuary-wallet
```

Or download a release, which is checked against its published checksums (look for `OK`). On Linux, which needs glibc 2.35 or newer, as in Ubuntu 22.04 and Debian 12 (on ARM64, use `A=aarch64-unknown-linux-gnu`):

```bash
V=v0.6.0 A=x86_64-unknown-linux-gnu
curl -fLO https://github.com/Letdown2491/electuary/releases/download/$V/electuary-$V-$A.tar.gz &&
curl -fLO https://github.com/Letdown2491/electuary/releases/download/$V/SHA256SUMS &&
grep $A SHA256SUMS | sha256sum -c &&
tar xzf electuary-$V-$A.tar.gz &&
sudo install electuary-$V-$A/electuary-wallet /usr/local/bin/
```

On a Mac with Apple silicon:

```bash
V=v0.6.0 A=aarch64-apple-darwin
curl -fLO https://github.com/Letdown2491/electuary/releases/download/$V/electuary-$V-$A.tar.gz &&
curl -fLO https://github.com/Letdown2491/electuary/releases/download/$V/SHA256SUMS &&
grep $A SHA256SUMS | shasum -a 256 -c &&
tar xzf electuary-$V-$A.tar.gz &&
sudo mkdir -p /usr/local/bin &&
sudo install electuary-$V-$A/electuary-wallet /usr/local/bin/
```

These commands are for bash and zsh.

## Create a wallet

Start fresh, with a small amount, and don't type in the recovery phrase that guards your savings. One server is enough, but two run by different people let the wallet compare their answers. The [network pulse page](https://electuary.xyz/pulse.html#servers) lists the public ones.

```bash
electuary-wallet create \
  --server https://node1.electuary.xyz \
  --server https://electuary.ruxit.tech
```

It shows a 24-word recovery phrase and a birthday block; write both down. Then it asks you to choose a password for the wallet file, twice, and syncs.

```bash
electuary-wallet receive
electuary-wallet balance
```

The first gives you an address to send a little to, and the second shows your balance.
