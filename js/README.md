# Electuary for browsers

A JavaScript library for building a private Scruple wallet in a browser extension or a web app. It finds payments, builds and signs transactions, and shares vaults, all in the browser. Servers never learn which addresses belong to the wallet.

It's the same wallet code as the [Kotlin library](https://github.com/Letdown2491/electuary/tree/main/kotlin), compiled to WebAssembly with [wasm-bindgen](https://github.com/rustwasm/wasm-bindgen), with TypeScript types. Its tests run in Node.js and in Chromium, Firefox and WebKit (Safari's engine), and [the example extension](https://github.com/Letdown2491/electuary/tree/main/js/example-extension) runs in Chrome and Firefox.

Nobody has independently audited this code. Don't trust it with real savings yet.

## Add it to an app

Install it from npm, or use the `electuary-js` file attached to each [release](https://github.com/Letdown2491/electuary/releases), which is the same package:

```sh
npm install electuary
```

Bundlers such as Vite and webpack pick up the WebAssembly file on their own. Without one, as in most extensions, copy `electuary.js`, `electuary_bg.wasm` and the `snippets` folder from `node_modules/electuary/pkg` into the app. Load it once before using anything else:

```js
import init, { Wallet, HttpServer, newPhrase, newWalletBirthday, feeRates } from "electuary";

await init();  // fetches electuary_bg.wasm from beside electuary.js
```

In Node.js, or anywhere `fetch` can't reach the file, pass its bytes: `await init({ module_or_path: bytes })`.

The TypeScript types use `Symbol.dispose`, so add `"esnext.disposable"` to `lib` in `tsconfig.json`, or set `skipLibCheck`.

## Use it

```js
// Make a wallet. Show the phrase and the birthday to the user, then wipe the phrase.
const phrase = newPhrase();
const wallet = Wallet.create(phrase, "mainnet", newWalletBirthday("mainnet"));
phrase.fill(0);

// Catch up with the chain.
const servers = [new HttpServer("https://node1.electuary.xyz"), new HttpServer("https://electuary.ruxit.tech")];
const report = await wallet.sync(servers, { onProgress: (p) => show(p) });
report.warnings.forEach(show);

// Get paid.
const address = wallet.receiveAddress();
const balance = wallet.balance().spendable;  // in grains: 1 XSL is 100,000,000

// Pay. Nothing is sent until submit.
const payment = wallet.preparePayment(recipient, { kind: "exact", grains: 150_000_000 }, (await feeRates(servers)).normal);
if (await userAccepts(payment.details())) await wallet.submit(servers, payment);
```

Every call is documented in `pkg/electuary.d.ts`, vaults and fee increases included. [`devnet.test.mjs`](test/devnet.test.mjs) is a working example of nearly all of them.

Amounts and heights are ordinary numbers. What goes wrong is thrown, or rejects the promise, as one of these:

- A `WalletError` from a wallet call, with a `kind`: `badPhrase`, `wrongPhrase`, `locked`, `busy`, `refused`, `unsure` or `failed`.
- A `TypeError` or `RangeError` when an argument is the wrong type, or a number isn't a whole one in range. That's a mistake in the app.
- A `ServerError` from `HttpServer`, when a server can't be reached or says no. Wallet calls turn these into `WalletError`s.
- A plain `Error` from `encryptPhrase`, `decryptPhrase` and the `HttpServer` constructor, with a message to show.
- Whatever an `AbortSignal` was aborted with.

## Rules for apps

**Keep the wallet off the page's main thread.** Making keys is slow in WebAssembly: a new wallet's first sync takes about 8 seconds, mostly making keys, and a 500-address vault takes about a minute. In an extension, keep the wallet in the background service worker. In a web app, keep it in a `Worker` and send it messages.

**Save after every change, and after every sync, even one that failed or was stopped.** `save()` returns everything the wallet knows except its recovery phrase. A stopped sync keeps its work, so the next one carries on from there:

```js
try {
  await wallet.sync(servers, { signal });
} finally {
  await store(wallet.save());
}
```

Browsers stop background scripts and close tabs without asking, so save about every 15 seconds during a long sync too. `save()` works while one is running, and what it returns is a few seconds old at most.

**Keep one `Wallet` for the whole app.** Two opened from the same save would overwrite each other's changes. In an extension, that means the background script owns it, and popups and pages ask it for what they show.

**Protect both halves.** Browser extensions are a favorite target for theft, through look-alike extensions, malicious updates and pages that trick users. The phrase can spend everything. Browsers have nothing like a phone's keystore, so ask the user for a password and store what `encryptPhrase(phrase, password)` gives. It takes a fraction of a second and 64 MB of memory on purpose, to slow down anyone guessing. WebAssembly never hands memory back, so the library keeps that 64 MB for as long as it's loaded: one more reason to keep it in the background script. The saved wallet can't spend, but it lists every address and payment, so keep it in the extension's own storage, never in a web page's `localStorage` where other scripts on the page can read it.

**Wipe phrases.** They're `Uint8Array`s rather than strings so that you can: call `phrase.fill(0)` as soon as you're done. The library clears its own memory as it frees it. `lock()` the wallet to drop its keys after a few minutes without use, and when the popup closes, and `unlock(phrase)` with the decrypted phrase to pay again. A locked wallet still syncs, though it can only watch addresses it has already made. JavaScript can't promise to wipe every copy of a string, so keep the password and the phrase in strings as briefly as you can.

**Offer device codes to people whose phrase is in use elsewhere.** Two wallets on one phrase can share eCash secrets and lose money, so SIP-0003 gives each extra device its own code, starting `xslsubA`. When someone enters a phrase, ask whether another app still uses it. If so, don't store the phrase, and ask for a code instead: `Wallet.create` takes one in place of a phrase, and `deviceCodeNumber` checks it. A code may have been used before, on a lost phone say, so leave the birthday out unless the user knows it: `newWalletBirthday` would hide older payments. A code's wallet has its own balance and can spend it, so protect the code like a phrase. Electuary doesn't make codes; the wallet with the phrase does.

**Stop the sync before paying.** Only one call can change the wallet at a time, and the others throw a `WalletError` of kind `busy`. Pass an `AbortSignal` in `sync`'s options and abort it; that loses nothing.

**Treat `unsure` as "maybe sent".** If the connection drops while sending, nobody knows whether the payment got out. The wallet keeps it as pending. Sync to find out, or call `resubmit`, which can't pay twice. Never make a new payment in its place. Only `refused` means it wasn't sent. An app that's closed while sending should also treat the payment as "maybe sent", so save as soon as it can.

**Use two servers or more, run by different people.** The wallet compares them, and that's how it catches one that lies. After each sync, `report.agreed` lists the servers that agreed, so you can ask for another when there's only one. `checkServer` checks a server before the user adds it.

**Don't call an unconfirmed payment received.** Until a payment is in a block, the wallet has only a server's word for it. Say that it's on its way.

**Check amounts as they're typed.** Nodes don't relay a payment smaller than `smallestPayment()` grains, and `preparePayment` refuses a smaller exact amount. Say so while the user types, before asking for the password.

**Show the details, not the request.** Before anyone confirms, show what `details()` returns for a payment, and everything `reviewVaultPayment` returns for a vault payment, warnings included.

**Prefer an extension to a web page for real money.** An extension's code is fixed when it's installed and reviewed. A web page's code comes from its server every time it loads, so whoever runs that server can change it for any visitor at any moment.

## In a browser extension

The library needs one addition to a Manifest V3 extension's security policy, to let it run WebAssembly:

```json
{
  "manifest_version": 3,
  "background": { "service_worker": "background.js", "type": "module" },
  "permissions": ["storage", "alarms"],
  "content_security_policy": {
    "extension_pages": "script-src 'self' 'wasm-unsafe-eval'; object-src 'self'"
  }
}
```

Servers allow requests from any extension or site, so no host permissions are needed.

Chrome stops a background service worker after about 30 seconds without events, and may stop a long one regardless. Expect any sync to be cut short: save as it goes, and the next one carries on. Use `chrome.alarms` to sync every few hours, and sync when the user opens the popup. Every sync shows servers the browser's IP address, so syncing more often also tells them more about when the user is online.

Firefox runs extension background scripts as event pages, which the same advice covers. The example extension has been tried in Firefox, and not yet in Safari.

### What a sync costs

Catching up, measured in Chromium on a laptop against one server, decoys included.

| Time away | No payments | A very busy wallet |
| --- | --- | --- |
| None | 0.3 s | 0.3 s |
| An hour | 0.4 s | 0.5 s |
| A day | 0.6 s | 2.7 s, 62 matching blocks |
| A week | 1.1 s | 16 s, 449 matching blocks |

A new wallet's first sync takes about 8 seconds against two servers, most of it making keys. Decoys double the number of blocks downloaded, which is most of the difference between the columns.

## Follow along while the app is open

To show payments within seconds, open a `WebSocket` to `wss://<server>/v1/stream` with `binaryType = "arraybuffer"`, and pass each message to `onStreamMessage(new Uint8Array(event.data))`. It says whether to do nothing, save and refresh, warn the user, or sync after a short random delay. Keep the delay, because it hides which message made the wallet sync. Close the socket when it's no longer needed, and sync after reconnecting. Drop the connection if a message is over 1 MB, since no honest one is.

## Bring your own networking

`HttpServer` uses the browser's `fetch`. To use a proxy or another transport, pass any object with `label()`, `get(path, signal)` and `post(path, body, signal)`:

- Resolve with the body of a successful answer, as a `Uint8Array`.
- Throw an error with `refused: true` for a 4xx status other than 429, and any other error for everything else. A payment is only reported as not sent if every server refused it, so don't mark a lost connection as refused.
- When a server answers 429 or 503 with a `Retry-After` header, pause every request to that server for that long, then try again.
- Try again if a connection drops while reading, but never repeat a `post` yourself.
- Give up on an answer that takes minutes, and stop when `signal` is aborted: the library has stopped waiting, perhaps because the user wants to pay.
- Don't follow redirects, and don't send cookies or anything else that identifies the user.

## Build it

You need Rust with the `wasm32-unknown-unknown` target, wasm-bindgen-cli at the version `Cargo.lock` names (`js/build.sh` says which if it's wrong), and Node.js 20 or newer for the tests.

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --locked --version <the version js/build.sh asks for>
js/build.sh          # the library, into js/pkg
cd js && npm test    # the tests, in Node.js
```

`npm run test:types` checks that the TypeScript types allow what the guide shows. `npm run test:browsers` runs the checks that depend on the browser (fetching across origins, redirects, aborting, workers) in headless Chromium, Firefox and WebKit. It needs `npm ci` and `npx playwright install --with-deps` first. `npm run test:extension` drives [the example extension](https://github.com/Letdown2491/electuary/tree/main/js/example-extension) in Chromium against the public servers, after `example-extension/build.sh`.

`JS=1 tools/devnet-e2e.sh` runs the bindings against a real Scruple node and Electuary server.
