# Electuary for Android

A Kotlin library for building a private Scruple wallet. It finds payments, builds and signs transactions, and shares vaults, all on the phone. Servers never learn which addresses belong to the wallet.

It's a wrapper around the Rust library [`electuary-client`](../crates/electuary-client), made with [UniFFI](https://github.com/mozilla/uniffi-rs). It needs Android 8.0 or newer on a 64-bit ARM phone.

Nobody has independently audited this code. Don't trust it with real savings yet.

## Add it to an app

Build it as described [below](#build-it), or download `electuary-android-<version>.aar` from a [release](https://github.com/Letdown2491/electuary/releases) that has one, and put it in your app's `libs` folder. Then add it and the two libraries it uses:

```kotlin
dependencies {
    implementation(files("libs/electuary-android-<version>.aar"))
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.11.0")
    implementation("net.java.dev.jna:jna:5.19.1@aar")
}
```

## Use it

```kotlin
// Make a wallet. Show the phrase and the birthday to the user, then wipe the phrase.
val phrase = newPhrase()
val wallet = Wallet.create(phrase, Network.MAINNET, newWalletBirthday(Network.MAINNET))

// Catch up with the chain, off the main thread.
val servers = listOf(HttpServer("https://node1.electuary.xyz"))
val report = withContext(Dispatchers.Default) { wallet.sync(servers, null) }
report.warnings.forEach(::show)

// Get paid.
val address = wallet.receiveAddress(Account.Main)
val balance = wallet.balance(Account.Main).spendable  // in grains: 1 XSL is 100,000,000

// Pay. Nothing is sent until submit.
val payment = wallet.preparePayment(recipient, SendAmount.Exact(150_000_000uL), feeRates(servers[0]).normal)
if (userAccepts(payment.details())) wallet.submit(servers, payment)
```

Every call is documented in the code, vaults and fee increases included. [`DevnetTest.kt`](src/test/kotlin/xyz/electuary/DevnetTest.kt) is a working example of nearly all of them.

## Rules for apps

**Keep long calls off the main thread.** `sync`, `createVault` and `joinVault` do heavy computing as well as waiting. Run them on `Dispatchers.Default`, even though `sync` is a suspend function.

**Save after every change, and after every sync, even one that failed or was cancelled.** `save()` returns everything the wallet knows except its recovery phrase. A cancelled sync keeps its work, so the next one carries on from there:

```kotlin
try {
    wallet.sync(servers, listener)
} finally {
    store(wallet.save())
}
```

`save()` can't include a sync that's still running. If Android might stop your app, cancel the sync and save first.

**Protect both halves.** The phrase can spend everything, so encrypt it with a key from the Android Keystore. The saved wallet can't spend, but it lists every address and payment, so keep it in private storage and out of cloud backups.

**Wipe phrases.** They're byte arrays rather than strings so that you can: call `phrase.fill(0)` as soon as you're done. The library clears its own memory as it frees it. `close()` the wallet to drop its keys when the app locks.

**Cancel the sync before paying.** Only one call can change the wallet at a time, and the others throw `WalletException.Busy`. Cancelling loses nothing.

**Treat `Unsure` as "maybe sent".** If the connection drops while sending, nobody knows whether the payment got out. The wallet keeps it as pending. Sync to find out, or call `resubmit`, which can't pay twice. Never make a new payment in its place. Only `Refused` means it wasn't sent. An app that's cancelled or killed while sending should also treat the payment as "maybe sent", so save as soon as the app can.

**Use two servers or more, run by different people.** The wallet compares them, and that's how it catches one that lies. With a single server it warns on every sync.

**Show the details, not the request.** Before anyone confirms, show what `details()` returns for a payment, and everything `reviewVaultPayment` returns for a vault payment, warnings included.

## Bring your own networking

`HttpServer` uses the platform's own HTTP client. To use another one, or a proxy, implement `Server`:

- Return the body of a successful answer.
- Throw `ServerException.Refused` for a 4xx status other than 429, and `ServerException.Failed` for everything else. A payment is only reported as not sent if every server refused it, so don't throw `Refused` for a lost connection.
- When a server answers 429 or 503 with a `Retry-After` header, pause every request to that server for that long, then try again.
- Don't follow redirects, and don't send anything that identifies the phone or the user. Many HTTP clients name the phone's model in the `User-Agent` header.

## Build it

You need Rust, JDK 17 or newer, and the Android SDK with NDK r27 or newer. The native build runs on Linux.

```sh
rustup target add aarch64-linux-android
export ANDROID_HOME=~/Android/Sdk ANDROID_NDK_HOME=~/Android/Sdk/ndk/<version>
kotlin/generate.sh
cd kotlin
./gradlew testDebugUnitTest   # the tests, on this computer
./gradlew publish             # the library, as a Maven repository in build/repo
```

`KOTLIN=1 tools/devnet-e2e.sh` runs the bindings against a real Scruple node and Electuary server.
