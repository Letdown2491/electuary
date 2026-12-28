package xyz.electuary

import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

private const val PHRASE_A = "abandon abandon abandon abandon abandon abandon abandon abandon " +
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon " +
    "abandon abandon abandon abandon art"
private const val PHRASE_B = "legal winner thank year wave sausage worth useful legal winner thank " +
    "year wave sausage worth useful legal winner thank year wave sausage worth title"

/** Device 1 of [PHRASE_A], from SIP-0003. */
internal const val CODE_A1 =
    "xslsubAAQEAAADdpX_NsIenK_CIWQ_HLRGyCgtodNE-VFvfCY84YGHNXLWcR" +
    "fBX9mbMQwZggJTZOcRZyI6kpfeihbg7KWuUha0QA87XVQ"

private fun wallet(phrase: String) = Wallet.create(phrase.toByteArray(), Network.DEVNET, null)

/** A server that answers every request the same way. */
private class Stub(val answer: suspend () -> ByteArray) : Server {
    override fun label() = "stub"
    override suspend fun get(path: String) = answer()
    override suspend fun post(path: String, body: ByteArray) = answer()
}

class WalletTest {
    @Test
    fun newPhrasesOpenWallets() {
        val phrase = newPhrase()
        assertEquals(24, String(phrase).split(" ").size)
        assertFalse(phrase.contentEquals(newPhrase()))
        Wallet.create(phrase, Network.MAINNET, newWalletBirthday(Network.MAINNET)).use {
            assertNull(it.tipHeight())
            val address = it.receiveAddress(Account.Main)
            assertEquals(AddressInfo(address, false), checkAddress(" $address\n", Network.MAINNET))
            assertThrows(WalletException.Failed::class.java) { checkAddress(address, Network.DEVNET) }
        }
    }

    @Test
    fun theSmallestPaymentIsNodesDustFloor() {
        assertEquals(5_000uL, smallestPayment())
    }

    @Test
    fun phrasesCanBeTypedLoosely() {
        val address = wallet(PHRASE_B).use { it.receiveAddress(Account.Main) }
        val typed = "  " + PHRASE_B.uppercase().replace(" ", "\n ") + " "
        assertEquals(address, wallet(typed).use { it.receiveAddress(Account.Main) })
    }

    @Test
    fun deviceCodesOpenTheirOwnWallet() {
        assertEquals(1u, deviceCodeNumber(" $CODE_A1\n".toByteArray()))
        val saved = wallet(CODE_A1).use {
            assertFalse(it.receiveAddress(Account.Main) == wallet(PHRASE_A).receiveAddress(Account.Main))
            it.save()
        }
        assertFalse(String(saved).contains("xslsub"))
        Wallet.openLocked(saved).use {
            assertThrows(WalletException.WrongPhrase::class.java) { it.unlock(PHRASE_A.toByteArray()) }
            it.unlock(CODE_A1.toByteArray())
            assertFalse(it.isLocked())
        }
        for (bad in listOf(PHRASE_A, CODE_A1.dropLast(1), CODE_A1.replace("AQEA", "AQIA"))) {
            assertThrows(WalletException.BadPhrase::class.java) { deviceCodeNumber(bad.toByteArray()) }
        }
        val e = assertThrows(WalletException.BadPhrase::class.java) { wallet(CODE_A1.dropLast(1)) }
        assertFalse(e.toString().contains("xslsub"))
    }

    @Test
    fun phrasesStayOutOfErrors() {
        for (bad in listOf(PHRASE_B.replace("title", "zebra"), "$PHRASE_B xylophonist", "hunter2 $PHRASE_B")) {
            val e = assertThrows(WalletException.BadPhrase::class.java) { wallet(bad) }
            for (word in bad.split(" ").filter { it.length > 4 }) {
                assertFalse("\"$word\" is in: $e", e.toString().contains(word))
            }
        }
    }

    @Test
    fun savedWalletsOpenOnlyWithTheirOwnPhrase() {
        val (setup, saved) = wallet(PHRASE_A).use {
            it.createVault("Savings", 2u, 2u, "a", 2u, null) to it.save()
        }
        assertFalse(String(saved).contains("abandon"))
        Wallet.open(PHRASE_A.toByteArray(), saved).use {
            assertEquals(listOf(setup), it.vaultSetups())
            assertArrayEquals(saved, it.save())
        }
        // Even though the wallet has never synced.
        assertThrows(WalletException.WrongPhrase::class.java) {
            Wallet.open(PHRASE_B.toByteArray(), saved)
        }
        assertThrows(WalletException.Failed::class.java) {
            Wallet.open(PHRASE_A.toByteArray(), "junk".toByteArray())
        }
    }

    @Test
    fun lockedWalletsCannotUseTheirKeys() {
        val saved = wallet(PHRASE_A).use { it.save() }
        Wallet.openLocked(saved).use { wallet ->
            assertTrue(wallet.isLocked())
            // Its first address is stored, so it can still be paid.
            val address = wallet.receiveAddress(Account.Main)
            assertEquals(0uL, wallet.balance(Account.Main).spendable)
            assertThrows(WalletException.Locked::class.java) {
                wallet.preparePayment(address, SendAmount.All, 1uL)
            }
            assertThrows(WalletException.Locked::class.java) {
                wallet.createVault("Savings", 2u, 2u, "a", 2u, null)
            }
            assertThrows(WalletException.WrongPhrase::class.java) {
                wallet.unlock(PHRASE_B.toByteArray())
            }
            assertTrue(wallet.isLocked())
            wallet.unlock(PHRASE_A.toByteArray())
            assertFalse(wallet.isLocked())
            // It has no coins, but now it gets as far as looking for some.
            assertThrows(WalletException.Failed::class.java) {
                wallet.preparePayment(address, SendAmount.All, 1uL)
            }
            wallet.lock()
            assertTrue(wallet.isLocked())
        }
    }

    @Test
    fun streamMessagesSayWhatToDo() {
        wallet(PHRASE_A).use { wallet ->
            // A reorg from block 2, as docs/protocol-v1.md encodes it.
            val action = wallet.onStreamMessage(byteArrayOf(1, 3, 2))
            assertTrue("$action", action is StreamAction.Sync && action.afterMs in 1_000uL..5_000uL)
            // A kind this version doesn't know.
            assertEquals(StreamAction.Nothing, wallet.onStreamMessage(byteArrayOf(1, 99)))
            assertThrows(WalletException.Failed::class.java) { wallet.onStreamMessage(ByteArray(0)) }
        }
    }

    @Test
    fun twoWalletsMakeAVault() {
        wallet(PHRASE_A).use { a ->
            wallet(PHRASE_B).use { b ->
                val keys = AtomicInteger()
                val listener = object : ProgressListener {
                    override fun onProgress(progress: Progress) {
                        keys.incrementAndGet()
                    }
                }
                val setup = a.createVault("Savings", 2u, 2u, "a", 20u, listener)
                assertEquals(20, keys.get())
                assertTrue(setup.mine)
                val invite = b.readVaultInvite(setup.message)
                assertEquals(InviteDetails("Savings", "a", 2u, 2u, 20u, false, false), invite)
                val reply = b.joinVault(setup.message, "b", null)
                assertTrue(b.readVaultInvite(setup.message).joined)

                val done = a.addVaultReply(reply) as ReplyAdded.Done
                assertEquals(setOf("a", "b"), done.vault.cosigners.toSet())
                val theirs = b.importVault(done.message)
                assertEquals(done.vault.copy(me = "b"), theirs)
                assertEquals(emptyList<VaultSetup>(), a.vaultSetups() + b.vaultSetups())

                val account = Account.Vault(theirs.id)
                assertEquals(a.receiveAddress(account), b.receiveAddress(account))
                assertTrue(checkAddress(a.receiveAddress(account), Network.DEVNET).vault)
                assertEquals(Balance(0u, 0u, 0u, 0u), a.balance(account))

                // A third wallet can watch it from a backup.
                wallet(String(newPhrase())).use { c ->
                    assertNull(c.importVault(a.exportVault(theirs.id)).me)
                }
            }
        }
    }

    @Test
    fun aCancelledSyncLetsGoOfTheWallet(): Unit = runBlocking {
        wallet(PHRASE_A).use { wallet ->
            val asked = CompletableDeferred<Unit>()
            val dropped = CompletableDeferred<Unit>()
            val server = Stub {
                asked.complete(Unit)
                try {
                    awaitCancellation()
                } finally {
                    dropped.complete(Unit)
                }
            }
            val sync = launch(Dispatchers.Default) { wallet.sync(listOf(server), null) }
            withTimeout(10_000) { asked.await() }
            // While it runs, reading works and changing doesn't.
            assertEquals(0uL, wallet.balance(Account.Main).spendable)
            assertThrows(WalletException.Busy::class.java) { wallet.forgetPending("00".repeat(32)) }
            withTimeout(10_000) {
                sync.cancelAndJoin()
                // The app's own request is cancelled too.
                dropped.await()
            }
            assertFalse(wallet.forgetPending("00".repeat(32)))
        }
    }

    @Test
    fun failuresInTheAppsCodeAreOrdinaryErrors(): Unit = runBlocking {
        wallet(PHRASE_A).use { wallet ->
            val failures = listOf<suspend () -> ByteArray>(
                { throw ServerException.Failed("no signal") },
                { throw ServerException.Refused("404 not found") },
                { throw IllegalStateException("a bug in the app") },
                { "junk".toByteArray() },
            )
            for (failure in failures) {
                val e = runCatching { wallet.sync(listOf(Stub(failure)), null) }.exceptionOrNull()
                assertTrue("$e", e is WalletException.Failed)
                assertNotNull(e!!.message)
            }
            val none = runCatching { wallet.sync(emptyList(), null) }.exceptionOrNull()
            assertTrue("$none", none is WalletException.Failed)
            assertFalse(wallet.forgetPending("00".repeat(32)))
        }
    }
}
