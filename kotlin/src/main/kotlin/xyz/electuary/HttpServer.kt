package xyz.electuary

import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URI
import java.net.URL
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext

/**
 * A [Server] over HTTPS, with nothing but the platform's own HTTP client.
 *
 * It waits out the pauses a busy server asks for, tries again when a connection drops, refuses
 * redirects and answers that are too large or too slow, and doesn't tell the server what phone
 * it's on. Write your own [Server] to use another HTTP client
 * or a proxy.
 *
 * @param url the server's address, such as `https://node1.electuary.xyz`
 * @param allowUnencrypted accept `http://` addresses. Anyone on the network can then see which
 *   blocks the wallet fetches, so keep it for tests.
 * @throws IllegalArgumentException if the address can't be used
 */
public class HttpServer(url: String, allowUnencrypted: Boolean = false) : Server {
    private val base = url.trim().trimEnd('/')

    /** When the server last asked for a pause, the [System.nanoTime] it ends at. */
    private val resumeAt = AtomicLong(System.nanoTime())

    /** Whether the server has ever answered. If not, there's no point in trying it again. */
    @Volatile
    private var reached = false

    /** Longest one answer can take to arrive, in nanoseconds. Shorter in tests. */
    internal var longestAnswer = PATIENCE

    init {
        val uri = runCatching { URI(base) }.getOrNull()
        require(uri != null && !uri.host.isNullOrEmpty()) { "$url isn't a server address" }
        require(uri.userInfo == null && uri.query == null && uri.fragment == null) {
            "$url isn't a plain server address"
        }
        require(uri.scheme == "https" || (allowUnencrypted && uri.scheme == "http")) {
            "$url doesn't start with https://"
        }
    }

    override fun label(): String = base

    override suspend fun get(path: String): ByteArray = request(path, null)

    override suspend fun post(path: String, body: ByteArray): ByteArray = request(path, body)

    private suspend fun request(path: String, body: ByteArray?): ByteArray {
        val giveUp = System.nanoTime() + PATIENCE
        var drops = 0
        while (true) {
            // Requests overlap, so they all wait here. If the rest carried on, they'd use up the
            // server's allowance as it refilled and leave this one waiting.
            var left = resumeAt.get() - System.nanoTime()
            while (left > 0) {
                delay(left / 1_000_000 + 1)
                left = resumeAt.get() - System.nanoTime()
            }
            val answer = try {
                exchange(path, body)
            } catch (e: IOException) {
                // Phones change networks and lose signal. Only reading is tried again: whether a
                // payment got through is for the wallet to work out.
                val again = reached && drops < RETRY_DELAYS.size && System.nanoTime() - giveUp < 0
                if (body == null && again) {
                    delay(RETRY_DELAYS[drops++])
                    continue
                }
                throw ServerException.Failed(e.message ?: "the connection failed")
            }
            reached = true
            if (answer.status in 200..299) return answer.body

            val busy = answer.status == 429 || answer.status == 503
            val pause = answer.retryAfter?.coerceAtLeast(1)?.takeIf { it <= MAX_PAUSE_SECONDS }
            if (busy && pause != null) {
                val until = System.nanoTime() + pause * 1_000_000_000
                if (until - giveUp < 0) {
                    resumeAt.accumulateAndGet(until) { a, b -> if (a - b > 0) a else b }
                    continue
                }
            }
            val reason = "${answer.status} ${printable(answer.body)}".trim()
            if (answer.status in 400..499 && answer.status != 429) {
                throw ServerException.Refused(reason)
            }
            throw ServerException.Failed(reason)
        }
    }

    private class Answer(val status: Int, val retryAfter: Long?, val body: ByteArray)

    /** Make one request, and hang up if the caller stops waiting for it. */
    private suspend fun exchange(path: String, body: ByteArray?): Answer = coroutineScope {
        val connection = URL(base + path).openConnection() as HttpURLConnection
        val answer = async(Dispatchers.IO) { send(connection, body) }
        try {
            answer.await()
        } catch (e: CancellationException) {
            withContext(NonCancellable + Dispatchers.IO) { connection.disconnect() }
            throw e
        }
    }

    private fun send(connection: HttpURLConnection, body: ByteArray?): Answer {
        val deadline = System.nanoTime() + longestAnswer
        connection.connectTimeout = 15_000
        connection.readTimeout = 60_000
        connection.useCaches = false
        // A redirect could send the wallet's requests to a server it didn't choose.
        connection.instanceFollowRedirects = false
        // Android's own names the phone's model.
        connection.setRequestProperty("User-Agent", "electuary")
        if (body != null) {
            connection.doOutput = true
            connection.setRequestProperty("Content-Type", "application/octet-stream")
            connection.setFixedLengthStreamingMode(body.size)
            connection.outputStream.use { it.write(body) }
        }
        val status = connection.responseCode
        val stream = if (status >= 400) connection.errorStream else connection.inputStream
        // Reading to the end lets the connection be used again.
        val bytes = stream?.use { readCapped(it, deadline) } ?: ByteArray(0)
        // Some versions of the platform's client pass off half an answer as a whole one.
        val expected = connection.contentLengthLong
        if (expected >= 0 && bytes.size.toLong() != expected) {
            throw IOException("the connection dropped halfway through an answer")
        }
        return Answer(status, connection.getHeaderField("Retry-After")?.trim()?.toLongOrNull(), bytes)
    }

    private companion object {
        /** Longest pause a server can ask for before the wallet gives up on it. */
        const val MAX_PAUSE_SECONDS = 30L

        /** Longest one request keeps trying, in nanoseconds. */
        const val PATIENCE = 120_000_000_000L

        /** How long to wait before each new try after a dropped connection, in milliseconds. */
        val RETRY_DELAYS = longArrayOf(500, 2_000, 5_000)

        /** Far above the largest block. More is a server trying to exhaust the phone's memory. */
        const val MAX_ANSWER = 32 shl 20

        fun readCapped(stream: InputStream, deadline: Long): ByteArray {
            val out = ByteArrayOutputStream()
            val buffer = ByteArray(16_384)
            while (true) {
                val n = stream.read(buffer)
                if (n < 0) return out.toByteArray()
                if (out.size() + n > MAX_ANSWER) throw IOException("the answer is far too large")
                if (System.nanoTime() - deadline > 0) throw IOException("the answer is taking far too long")
                out.write(buffer, 0, n)
            }
        }

        /** A server's message, safe to show. */
        fun printable(body: ByteArray): String =
            String(body, 0, minOf(body.size, 1_200), Charsets.UTF_8)
                .map { if (it.isISOControl()) ' ' else it }
                .take(300)
                .joinToString("")
                .trim()
    }
}
