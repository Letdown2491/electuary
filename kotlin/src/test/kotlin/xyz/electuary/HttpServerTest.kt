package xyz.electuary

import com.sun.net.httpserver.HttpExchange
import com.sun.net.httpserver.HttpServer as TestServer
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.util.Collections
import java.util.concurrent.Executors
import kotlin.concurrent.thread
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
    fun droppedConnectionsAreTriedAgainOnlyForReading() {
        val arrivals = Collections.synchronizedList(mutableListOf<String>())
        // Hangs up halfway through its first answer for /a, and every answer for /tx.
        val listener = ServerSocket(0, 10, InetAddress.getLoopbackAddress())
        val thread = thread {
            while (true) {
                val socket = runCatching { listener.accept() }.getOrNull() ?: break
                socket.use {
                    val request = it.getInputStream().bufferedReader()
                    val path = request.readLine()?.split(" ")?.get(1) ?: return@use
                    var length = 0
                    while (true) {
                        val line = request.readLine()
                        if (line.isNullOrEmpty()) break
                        if (line.startsWith("Content-Length:", true)) length = line.substringAfter(":").trim().toInt()
                    }
                    repeat(length) { request.read() }
                    arrivals += path
                    val drop = path == "/tx" || arrivals.count { a -> a == "/a" } == 1
                    val size = if (drop) 100 else 2
                    val answer = "HTTP/1.1 200 OK\r\nContent-Length: $size\r\nConnection: close\r\n\r\nok"
                    it.getOutputStream().write(answer.toByteArray())
                }
            }
        }
        listener.use {
            runBlocking {
                val server = HttpServer("http://127.0.0.1:${listener.localPort}", allowUnencrypted = true)
                server.get("/first")
                assertEquals("ok", String(server.get("/a")))
                val e = runCatching { server.post("/tx", ByteArray(1)) }.exceptionOrNull()
                assertTrue("$e", e is ServerException.Failed)
            }
        }
        thread.join()
        assertEquals(listOf("/first", "/a", "/a", "/tx"), arrivals.toList())
    }

    @Test
    fun stalledServersDontHoldTheWalletUp() {
        val release = java.util.concurrent.CountDownLatch(1)
        serving({ x ->
            if (x.requestURI.path == "/silent") {
                release.await()
            } else {
                // A byte now and then keeps a connection from timing out.
                x.sendResponseHeaders(200, 0)
                runCatching {
                    while (release.count > 0) {
                        x.responseBody.write(0)
                        x.responseBody.flush()
                        Thread.sleep(50)
                    }
                }
            }
        }) { server ->
            try {
                // Cancelling works straight away, as when someone wants to pay during a sync.
                val job = kotlinx.coroutines.CoroutineScope(kotlinx.coroutines.Dispatchers.Default).async { server.get("/silent") }
                delay(500)
                val start = System.nanoTime()
                job.cancel()
                job.join()
                assertTrue(System.nanoTime() - start < 2_000_000_000)

                server.longestAnswer = 1_000_000_000
                val e = kotlinx.coroutines.withTimeout(10_000) { runCatching { server.get("/drip") }.exceptionOrNull() }
                assertTrue("$e", e is ServerException.Failed)
            } finally {
                release.countDown()
            }
        }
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
