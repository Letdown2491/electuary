# Electuary for Android

A Kotlin library for building a private Scruple wallet. It finds payments, builds and signs transactions, and shares vaults, all on the phone. Servers never learn which addresses belong to the wallet.

It's a wrapper around the Rust library [`electuary-client`](../crates/electuary-client), made with [UniFFI](https://github.com/mozilla/uniffi-rs). It needs Android 8.0 or newer on a 64-bit ARM phone.

Nobody has independently audited this code. Don't trust it with real savings yet.

[Garner Wallet](https://github.com/Letdown2491/garner-wallet) is a complete app that puts everything below together, apart from vaults.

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
val payment = wallet.preparePayment(recipient, SendAmount.Exact(150_000_000uL), feeRates(servers).normal)
if (userAccepts(payment.details())) wallet.submit(servers, payment)
```

Every call is documented in the code, vaults and fee increases included. [`DevnetTest.kt`](src/test/kotlin/xyz/electuary/DevnetTest.kt) is a working example of nearly all of them.

## Rules for apps

**Keep long calls off the main thread.** `sync`, `createVault` and `joinVault` do heavy computing as well as waiting. Run them on `Dispatchers.Default`, even though `sync` is a suspend function.

**Save after every change, and after every sync, even one that failed or was canceled.** `save()` returns everything the wallet knows except its recovery phrase. A canceled sync keeps its work, so the next one carries on from there:

```kotlin
try {
    wallet.sync(servers, listener)
} finally {
    store(wallet.save())
}
```

Android can kill an app without warning, so save about every 15 seconds during a long sync too. `save()` works while one is running, and what it returns is a few seconds old at most. It's fine to call it from the progress listener.

**Keep one `Wallet` for the whole app.** Share it between your screens and your background work. Two of them opened from the same save would overwrite each other's changes.

**Protect both halves.** The phrase can spend everything, so encrypt it with a key from the Android Keystore. The saved wallet can't spend, but it lists every address and payment, so keep it in private storage and out of cloud backups.

**Wipe phrases.** They're byte arrays rather than strings so that you can: call `phrase.fill(0)` as soon as you're done. The library clears its own memory as it frees it. `lock()` the wallet to drop its keys when the app locks.

**Offer device codes to people whose phrase is in use elsewhere.** Two wallets on one phrase can share eCash secrets and lose money, so SIP-0003 gives each extra device its own code, starting `xslsubA`. When someone enters a phrase, ask whether another app still uses it. If so, don't store the phrase, and ask for a code instead: `Wallet.create` takes one in place of a phrase, and `deviceCodeNumber` checks it. A code may have been used before, on a lost phone say, so pass a null birthday unless the user knows it: `newWalletBirthday` would hide older payments. A code's wallet has its own balance and can spend it, so protect the code like a phrase. Electuary doesn't make codes; the wallet with the phrase does.

**Cancel the sync before paying.** Only one call can change the wallet at a time, and the others throw `WalletException.Busy`. Canceling loses nothing.

**Treat `Unsure` as "maybe sent".** If the connection drops while sending, nobody knows whether the payment got out. The wallet keeps it as pending. Sync to find out, or call `resubmit`, which can't pay twice. Never make a new payment in its place. Only `Refused` means it wasn't sent. An app that's canceled or killed while sending should also treat the payment as "maybe sent", so save as soon as the app can.

**Use two servers or more, run by different people.** The wallet compares them, and that's how it catches one that lies. After each sync, `report.agreed` lists the servers that agreed, so you can ask for another when there's only one. `checkServer` checks a server before the user adds it.

**Don't call an unconfirmed payment received.** Until a payment is in a block, the wallet has only a server's word for it. Say that it's on its way.

**Check amounts as they're typed.** Nodes don't relay a payment smaller than `smallestPayment()` grains, and `preparePayment` refuses a smaller `SendAmount.Exact`. Say so while the user types, before asking for a fingerprint or anything else that unlocks the wallet.

**Show the details, not the request.** Before anyone confirms, show what `details()` returns for a payment, and everything `reviewVaultPayment` returns for a vault payment, warnings included.

## Sync in the background

Android pauses apps that aren't on screen and drops their connections, so a phone wallet mostly catches up rather than following along. That's cheap: with nothing new, a sync is a few small requests, and the next section has the costs after longer gaps.

Use WorkManager, and open the wallet locked. A locked wallet can sync without its recovery phrase, so the phrase can stay behind the user's fingerprint:

```kotlin
class SyncWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        val wallet = walletForThisApp()  // the shared one, or Wallet.openLocked(saved)
        return try {
            val report = wallet.sync(servers, null)
            notifyAbout(report)
            Result.success()
        } catch (e: WalletException.Busy) {
            Result.success()  // the app is open and syncing already
        } catch (e: WalletException) {
            Result.retry()
        } finally {
            store(wallet.save())
        }
    }
}

val request = PeriodicWorkRequestBuilder<SyncWorker>(6, TimeUnit.HOURS)
    .setConstraints(Constraints(requiredNetworkType = NetworkType.CONNECTED))
    .build()
WorkManager.getInstance(context)
    .enqueueUniquePeriodicWork("sync", ExistingPeriodicWorkPolicy.KEEP, request)
```

- **How often:** every few hours is plenty for noticing payments. Each sync shows servers the phone's IP address, so syncing more often also tells them more about when the phone is on and where it connects from.
- **When Android stops the work,** the coroutine is canceled, the `finally` saves, and the next sync carries on.
- **When `report.needsUnlock` is true,** the wallet has used up its spare addresses, which takes about 20 payments without an unlock. It still finds payments to the ones it knows, including the one `receiveAddress` gives out. Sync once more after the user next unlocks it.
- **Always sync when the app opens.** Phones often delay background work, sometimes by days.

### What a sync costs

Measured on a Pixel 9a against one server, decoys included. The data leaves out what HTTPS itself adds.

| Time away | No payments | A very busy wallet |
| --- | --- | --- |
| None | 0.7 s, 2 KB | 0.9 s, 2 KB |
| An hour | 1.0 s, 15 KB | 1.3 s, 18 KB for 3 matching blocks |
| A day | 1.3 s, 47 KB | 3.2 s, 126 KB for 53 |
| A week | 1.7 s, 219 KB | 18 s, 2.4 MB for 453 |

Decoys double the number of blocks downloaded, which is most of the difference between the columns. The saved wallet stays under 1 MB, plus its transactions, because blocks older than about five weeks are dropped once they've been searched.

## Follow along while the app is open

To show payments within seconds, open a WebSocket to `wss://<server>/v1/stream` with your HTTP library, such as OkHttp, and pass each binary message to `onStreamMessage`. It says whether to do nothing, save and refresh, warn the user, or sync after a short random delay. Keep the delay, because it hides which message made the wallet sync. Close the socket when the app leaves the screen, and sync after reconnecting if the first message asks for it. Turn off redirects, and drop the connection if a message is over 1 MB, since no honest one is.

## Bring your own networking

`HttpServer` uses the platform's own HTTP client. To use another one, or a proxy, implement `Server`:

- Return the body of a successful answer.
- Throw `ServerException.Refused` for a 4xx status other than 429, and `ServerException.Failed` for everything else. A payment is only reported as not sent if every server refused it, so don't throw `Refused` for a lost connection.
- When a server answers 429 or 503 with a `Retry-After` header, pause every request to that server for that long, then try again.
- Try again if a connection drops while reading, but never repeat a `post` yourself.
- Give up on an answer that takes minutes, however steadily it trickles in, and stop at once when the call is canceled. The user may be waiting to pay.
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
