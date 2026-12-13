package xyz.electuary

import com.sun.net.httpserver.HttpExchange
import com.sun.net.httpserver.HttpServer as TestServer
import java.net.InetAddress
import java.net.InetSocketAddress
import java.util.Collections
import java.util.concurrent.Executors
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class HttpServerTest {
    /** Run [test] against a local server that answers with [answer]. */
    private fun serving(answer: (HttpExchange) -> Unit, test: suspend (HttpServer) -> Unit) {
        val threads = Executors.newCachedThreadPool()
        val server = TestServer.create(InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 0)
        server.executor = threads
        server.createContext("/") { exchange -> exchange.use(answer) }
        server.start()
        try {
            val url = "http://127.0.0.1:${server.address.port}/"
            runBlocking { test(HttpServer(url, allowUnencrypted = true)) }
        } finally {
            server.stop(0)
            threads.shutdownNow()
        }
    }

    private fun HttpExchange.reply(status: Int, body: String) {
        val bytes = body.toByteArray()
        sendResponseHeaders(status, if (bytes.isEmpty()) -1 else bytes.size.toLong())
        if (bytes.isNotEmpty()) responseBody.write(bytes)
    }

    @Test
    fun requestsCarryTheirBodyAndNothingAboutThePhone() {
        serving({ x ->
            val agent = x.requestHeaders.getFirst("User-Agent")
            x.reply(200, "${x.requestMethod} ${x.requestURI} $agent ${String(x.requestBody.readBytes())}")
        }) { server ->
            assertEquals("GET /v1/status electuary ", String(server.get("/v1/status")))
            assertEquals("POST /v1/tx electuary hi", String(server.post("/v1/tx", "hi".toByteArray())))
        }
    }

    @Test
    fun everyRequestWaitsOutAPause() {
        val arrivals = Collections.synchronizedList(mutableListOf<Long>())
        serving({ x ->
            arrivals += System.nanoTime()
            if (arrivals.size == 1) {
                x.responseHeaders.add("Retry-After", "1")
                x.reply(429, "")
            } else {
                x.reply(200, "ok")
            }
        }) { server ->
            kotlinx.coroutines.coroutineScope {
                val first = async { server.get("/a") }
                delay(300)
                val second = async { server.get("/b") }
                assertArrayEquals("ok".toByteArray(), first.await())
                assertArrayEquals("ok".toByteArray(), second.await())
            }
        }
        assertEquals(3, arrivals.size)
        for (later in arrivals.drop(1)) assertTrue(later - arrivals[0] >= 950_000_000)
    }

    @Test
    fun refusalsDifferFromFailures() {
        serving({ x ->
            when (x.requestURI.path) {
                "/refused" -> x.reply(400, "bad\u001b[2Jtransaction\n")
                "/busy" -> x.reply(429, "slow down")
                "/elsewhere" -> {
                    x.responseHeaders.add("Location", "/ok")
                    x.reply(302, "")
                }
                "/ok" -> x.reply(200, "ok")
                else -> x.reply(502, "")
            }
        }) { server ->
            val refused = runCatching { server.post("/refused", ByteArray(1)) }.exceptionOrNull()
            assertEquals("400 bad [2Jtransaction", (refused as ServerException.Refused).reason)
            for (path in listOf("/busy", "/elsewhere", "/broken")) {
                val e = runCatching { server.get(path) }.exceptionOrNull()
                assertTrue("$path: $e", e is ServerException.Failed)
            }
        }
        val gone = runCatching { runBlocking { HttpServer("http://127.0.0.1:1", true).get("/") } }
        assertTrue(gone.exceptionOrNull() is ServerException.Failed)
    }

    @Test
    fun onlyPlainHttpsAddressesAreAccepted() {
        HttpServer("https://example.org/")
        for (bad in listOf("http://example.org", "example.org", "https://", "https://a@b.org", "ftp://b.org", "")) {
            assertThrows(bad, IllegalArgumentException::class.java) { HttpServer(bad) }
        }
    }
}
