# Example extension

A small Scruple wallet as a browser extension, to show how the [JavaScript library](..) fits into one. It makes or restores a wallet, syncs in the background, shows the balance, history and an address to be paid at, and sends. It runs in Chrome and Firefox from the same files.

It's an example, not a wallet for real savings: it has no vaults, fee increases, address book or live updates, and it hasn't been reviewed as a product. [Garner for browsers](https://github.com/Letdown2491/garner-extension) grew from it, and is where a fuller wallet is being built.

## Try it

Build the library, then copy it in:

```sh
js/build.sh
js/example-extension/build.sh
```

- **Chrome:** open `chrome://extensions`, turn on developer mode, choose "Load unpacked" and pick `js/example-extension`.
- **Firefox:** open `about:debugging#/runtime/this-firefox`, choose "Load Temporary Add-on…" and pick `js/example-extension/web-ext-artifacts/electuary-example.zip`. Firefox forgets it when it closes. The zip also works when Firefox is a Flatpak that can't read the folder.

It starts on mainnet with the two public servers. To try payments without real coins, run a Scruple devnet node with an Electuary server in front of it ([running a server](../../docs/running-a-server.md) explains how), mine to the wallet's address, and choose Devnet under "Network and servers" when making the wallet. It expects the server at `http://127.0.0.1:8750`, which you can change there.

## How it's built

- **The background script owns the wallet** ([`background.js`](background.js)). The popup ([`popup.js`](popup.js)) only shows what it's told and asks for things to be done, so there's only ever one `Wallet`.
- **The phrase is stored encrypted** with the password, using `encryptPhrase`. The saved wallet is stored as it is, since it can't spend.
- **The wallet opens locked.** Chrome stops the background script when it's idle, and the wallet comes back with `Wallet.openLocked`, which can sync and show everything without the password. Paying asks for the password, and closing the popup locks the wallet again.
- **It syncs** when the popup opens and every 30 minutes with `chrome.alarms`, saving every 15 seconds as it goes, since the browser can stop it at any time. A payment stops the sync first, which loses nothing.
- **"Maybe sent" is handled:** if the connection drops while sending, it says the payment may have gone out, and doesn't offer to send it again.
- **The manifest** allows `'wasm-unsafe-eval'`, which WebAssembly needs, and asks for access only to the servers it uses. It names both a `service_worker`, for Chrome, and `scripts`, for Firefox, which each use one and ignore the other.
