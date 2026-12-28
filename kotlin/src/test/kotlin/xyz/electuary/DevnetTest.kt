package xyz.electuary

import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test

private val XSL = 100_000_000uL

/** Wallets on a real node and server. `KOTLIN=1 tools/devnet-e2e.sh` starts both and runs this. */
class DevnetTest {
    private val url = System.getenv("ELECTUARY_DEVNET").orEmpty()
    private val server by lazy { HttpServer(url, allowUnencrypted = true) }
    private val servers by lazy { listOf<Server>(server) }

    private fun rpc(method: String, params: String): String {
        val connection = URL(System.getenv("ELECTUARY_DEVNET_RPC")!!).openConnection() as HttpURLConnection
        val cookie = File(System.getenv("ELECTUARY_DEVNET_COOKIE")!!).readText().trim()
        connection.setRequestProperty("Content-Type", "application/json")
        connection.setRequestProperty("X-Scruple-Cookie", cookie)
        connection.readTimeout = 600_000
        connection.doOutput = true
        connection.outputStream.use { it.write("""{"method":"$method","params":$params}""".toByteArray()) }
        return connection.inputStream.use { String(it.readBytes()) }
    }

    /** Mine [blocks] to [address], and wait for the server to have them. */
    private suspend fun mine(address: String, blocks: Int) {
        val threads = System.getenv("ELECTUARY_DEVNET_THREADS")
        rpc("mine", """{"address":"$address","blocks":$blocks,"threads":$threads}""")
        val height = Regex(""""height":\s*(\d+)""").find(rpc("info", "{}"))!!.groupValues[1]
        withTimeout(30_000) {
            while (runCatching { server.get("/v1/filter-header/$height") }.isFailure) {
                kotlinx.coroutines.delay(250)
            }
        }
    }

    private fun Wallet.spendable(account: Account = Account.Main) = balance(account).spendable

    @Test
    fun walletsReceivePayAndShareAVault(): Unit = runBlocking(Dispatchers.Default) {
        assumeTrue("ELECTUARY_DEVNET isn't set", url.isNotEmpty())
        val phrase = newPhrase()
        var a = Wallet.create(phrase, Network.DEVNET, null)
        // The other wallet runs on a device code instead of a phrase.
        val b = Wallet.create(CODE_A1.toByteArray(), Network.DEVNET, null)
        val bAddress = b.receiveAddress(Account.Main)
        mine(a.receiveAddress(Account.Main), 2)
        mine(bAddress, 3)

        // The app is stopped after the first block comes in. It saves, and opens again later.
        val blocks = AtomicInteger()
        val stuck = CompletableDeferred<Unit>()
        val slow = object : Server by server {
            override suspend fun get(path: String): ByteArray {
                if (path.startsWith("/v1/block/") && blocks.incrementAndGet() > 1) {
                    stuck.complete(Unit)
                    awaitCancellation()
                }
                return server.get(path)
            }
        }
        val sync = launch { a.sync(listOf(slow), null) }
        withTimeout(60_000) { stuck.await() }
        sync.cancelAndJoin()
        val saved = a.save()
        a.close()
        a = Wallet.open(phrase, saved)
        assertNotNull("the cancelled sync's headers were lost", a.tipHeight())
        val report = a.sync(servers, null)
        // With one server, nothing else could agree.
        assertEquals(emptyList<String>(), report.warnings)
        assertEquals(1, report.agreed.size)
        // Blocks near the tip don't count, so this short chain may have nothing to compare.
        assertTrue(a.checkServer(servers[0]).agrees != false)
        assertEquals(2uL * XSL, a.spendable())
        assertEquals(2, a.history(Account.Main).count { it.coinbase })

        // Two payments made from the same coins: the second is refused, and not kept.
        val fees = feeRates(servers)
        assertTrue("$fees", fees.minimum >= 1uL)
        val first = a.preparePayment(bAddress, SendAmount.Exact(XSL / 2uL), 1uL)
        val second = a.preparePayment(bAddress, SendAmount.All, 1uL)
        assertEquals(bAddress, first.details().address)
        assertEquals(listOf(url), a.submit(servers, first).acceptedBy)
        val refused = runCatching { a.submit(servers, second) }.exceptionOrNull()
        assertTrue("$refused", refused is WalletException.Refused)
        assertEquals(listOf(first.details().txid), a.pending())

        // In the background, the other wallet stays locked. It finds payments all the same. It
        // has never synced with its phrase, so it has no spare addresses, and says it needs it.
        Wallet.openLocked(b.save()).use { locked ->
            assertTrue(locked.sync(servers, null).needsUnlock)
            // The server lists new payments every few seconds.
            withTimeout(30_000) {
                while (locked.balance(Account.Main).incoming == 0uL) {
                    kotlinx.coroutines.delay(500)
                    locked.sync(servers, null)
                }
            }
            assertEquals(XSL / 2uL, locked.balance(Account.Main).incoming)
            assertTrue(locked.isLocked())
        }

        // The other wallet sees it coming, and the sender raises its fee.
        b.sync(servers, null)
        assertEquals(XSL / 2uL, b.balance(Account.Main).incoming)
        val bump = a.prepareBump(first.details().txid, 5uL)
        assertTrue(bump.details().fee > first.details().fee)
        a.submitBump(servers, bump)
        assertEquals(listOf(bump.details().txid), a.pending())
        mine(bAddress, 1)
        a.sync(servers, null)
        assertEquals(emptyList<String>(), a.pending())
        assertEquals(2uL * XSL - XSL / 2uL - bump.details().fee, a.spendable())

        // A vault, paid into over a connection that drops before the answer arrives.
        val setup = a.createVault("Kotlin", 2u, 2u, "a", 10u, null)
        val done = a.addVaultReply(b.joinVault(setup.message, "b", null)) as ReplyAdded.Done
        b.importVault(done.message)
        val vault = Account.Vault(done.vault.id)
        val lossy = object : Server by server {
            override suspend fun post(path: String, body: ByteArray): ByteArray {
                server.post(path, body)
                throw ServerException.Failed("the connection dropped")
            }
        }
        val funding = a.preparePayment(b.receiveAddress(vault), SendAmount.Exact(XSL), 1uL)
        val unsure = runCatching { a.submit(listOf(lossy), funding) }.exceptionOrNull()
        assertTrue("$unsure", unsure is WalletException.Unsure)
        assertEquals(listOf(funding.details().txid), a.pending())
        println("sending it again: ${runCatching { a.resubmit(servers, funding.details().txid) }}")
        assertEquals(listOf(funding.details().txid), a.pending())
        mine(bAddress, 1)
        a.sync(servers, null)
        b.sync(servers, null)
        assertEquals(emptyList<String>(), a.pending())
        assertEquals(XSL, a.spendable(vault))
        assertEquals(XSL, b.spendable(vault))

        // One cosigner proposes and signs, the other signs and sends.
        val coins = a.coins(vault).map { it.id }
        val proposal = a.proposeVaultPayment(done.vault.id, bAddress, SendAmount.Exact(XSL / 4uL), 1uL, coins)
        assertEquals(emptyList<VaultPayment>(), a.openVaultPayments(done.vault.id))
        assertEquals(listOf(PaidTo(bAddress, XSL / 4uL)), proposal.paid)
        val half = a.signVaultPayment(proposal.message)
        assertEquals(listOf("a"), half.signedBy)
        assertEquals(listOf(half), a.openVaultPayments(done.vault.id))
        assertEquals(false, half.ready)
        val early = runCatching { a.submitVaultPayment(servers, half.message) }.exceptionOrNull()
        assertTrue("$early", early is WalletException.Failed)
        assertEquals(half, b.reviewVaultPayment(half.message))
        val full = b.signVaultPayment(half.message)
        assertTrue(full.ready)
        assertEquals(full.txid, b.submitVaultPayment(servers, full.message).txid)
        assertEquals(emptyList<VaultPayment>(), b.openVaultPayments(done.vault.id))
        mine(bAddress, 1)
        for (w in listOf(a, b)) {
            w.sync(servers, null)
            assertEquals(XSL - XSL / 4uL - full.fee, w.spendable(vault))
            assertEquals(emptyList<VaultPayment>(), w.openVaultPayments(done.vault.id))
        }

        // Restored from its phrase or its code, each wallet comes out the same.
        for ((wallet, secret) in listOf(a to phrase, b to CODE_A1.toByteArray())) {
            Wallet.create(secret, Network.DEVNET, null).use { restored ->
                restored.sync(servers, null)
                assertEquals(wallet.balance(Account.Main), restored.balance(Account.Main))
                assertEquals(wallet.history(Account.Main), restored.history(Account.Main))
            }
        }
        a.close()
        b.close()
    }
}
