package ai.caudra.android.terminal

import ai.caudra.android.network.Credentials
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerStore
import java.io.IOException
import java.util.Base64
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okio.Buffer
import okio.ByteString
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

private fun control(fields: String) = Buffer().writeByte(0).writeUtf8(fields).readByteString()
private fun data(text: String) = Buffer().writeByte(1).writeUtf8(text).readByteString()

class TerminalLinkTest {
    private val drawn = mutableListOf<Pair<String, Boolean>>()
    private val draw: (ByteArray, Boolean) -> Unit = { bytes, replay -> drawn.add(bytes.decodeToString() to replay) }

    @Test fun replayWaitsForFenceAndOnlyAnswersUnseenSuffix() {
        val replay = TerminalReplay(10)
        replay.accept(data("old"), draw)
        assertEquals(2L, replay.accept(control("""{"inputAck":2}"""), draw))
        replay.accept(data("more"), draw)
        assertTrue(drawn.isEmpty())
        assertEquals(10L, replay.cursor)
        replay.accept(control("""{"truncated":true,"cursor":99,"unanswered":5}"""), draw)
        replay.accept(data("é"), draw)
        assertEquals(listOf("\u0018\u001bc" to true, "ol" to true, "dmore" to false, "é" to false), drawn)
        assertEquals(101L, replay.cursor)
    }

    @Test fun invalidFenceAndPartialReplayNeverReachScreen() {
        for (fence in listOf(
            """{"cursor":9,"truncated":true,"unanswered":4}""",
            """{"cursor":-1,"truncated":false}""",
            """{"cursor":9,"truncated":"false"}""",
            """{"cursor":9,"truncated":true,"unanswered":0.5}""",
        )) {
            val replay = TerminalReplay(6)
            replay.accept(data("old"), draw)
            assertThrows(IOException::class.java) { replay.accept(control(fence), draw) }
            assertFalse(replay.live)
            assertEquals(6L, replay.cursor)
        }
        val frame = data("x".repeat(64 * 1024))
        val replay = TerminalReplay()
        repeat(33) { replay.accept(frame, draw) }
        assertThrows(IOException::class.java) { replay.accept(data("!"), draw) }
        assertTrue(drawn.isEmpty())
    }

    @Test fun checkoutsUseEachWorktreeAndFoldersOutsideGit() {
        val projects = JSONArray("""[
            {"name":"One","root":"/one","worktrees":null},
            {"name":"Two","root":"/two","worktrees":[
                {"root":"/two","branch":"main"},{"root":"/other","branch":null}
            ]}
        ]""")
        assertEquals(listOf(
            TerminalChoice("One", "/one"), TerminalChoice("Two · main", "/two"), TerminalChoice("Two · other", "/other"),
        ), checkouts(projects))
        val terminal = JSONObject("""{"cwd":"/other","id":7,"command":null,"exited":true}""")
        assertEquals(TerminalChoice("other · 7", "/other", 7, true), terminalInfo(terminal))
    }

    @Test fun socketResumesCommittedOutputAndResendsOnlyUnacknowledgedInput() = runBlocking {
        val host = MockWebServer()
        val server = Server("A".repeat(22), "Desk")
        val origin = host.url("/").toString().dropLast(1)
        val credentials = Credentials(server, "A".repeat(43), server.id, "A".repeat(43), origin, emptyList())
        val client = ServerClient(object : ServerStore {
            override fun read() = listOf(credentials)
            override fun write(records: List<Credentials>) = Unit
        })
        val messages = Channel<Pair<WebSocket, ByteString>>(Channel.UNLIMITED)
        val sizes = Channel<JSONObject>(Channel.UNLIMITED)
        val listener = object : WebSocketListener() {
            override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                messages.trySend(webSocket to bytes)
            }
        }
        host.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse = when (request.path) {
                "/auth/challenge" -> {
                    val nonce = JSONObject(request.body.readUtf8()).getString("nonce")
                    val mac = Mac.getInstance("HmacSHA256")
                    mac.init(SecretKeySpec(ByteArray(32), mac.algorithm))
                    mac.update("caudra pairing proof v1\u0000${server.id}\u0000$origin\u0000".toByteArray())
                    mac.update(Base64.getUrlDecoder().decode(nonce))
                    val proof = Base64.getUrlEncoder().withoutPadding().encodeToString(mac.doFinal(byteArrayOf(0)))
                    MockResponse().setBody("""{"proof":"$proof"}""")
                }
                "/api/n/self/terminals/7/ticket" -> if (request.method == "POST") {
                    MockResponse().setBody("""{"ticket":"once"}""")
                } else MockResponse().setResponseCode(405)
                "/api/n/self/terminals/7/connect" -> {
                    val offered = request.getHeader("Sec-WebSocket-Protocol")
                    if (offered == "caudra.terminal, caudra.ticket.once") {
                        MockResponse().withWebSocketUpgrade(listener).setHeader("Sec-WebSocket-Protocol", "caudra.terminal")
                    } else MockResponse().setResponseCode(403)
                }
                "/api/n/self/terminals/7" -> {
                    sizes.trySend(JSONObject(request.body.readUtf8()))
                    MockResponse().setResponseCode(204)
                }
                else -> MockResponse().setResponseCode(404)
            }
        }
        try {
            withTimeout(10_000) {
                val link = TerminalLink(client, server, 7, "Shell")
                link.resize(80, 24, 9, 18)
                val running = launch { link.run(draw) }
                val (first, start) = messages.receive()
                val initial = hello(start)
                assertEquals(1L, initial.getLong("seq"))
                assertEquals(0L, initial.getLong("cursor"))
                val size = sizes.receive()
                assertEquals(720, size.getInt("pixelWidth"))
                assertEquals(432, size.getInt("pixelHeight"))
                first.send(data("old"))
                first.send(control("""{"cursor":3,"truncated":false}"""))
                val paste = ByteArray(64 * 1024) { it.toByte() }
                assertTrue(link.input(paste))
                val part = messages.receive().second
                val last = messages.receive().second
                assertEquals(64 * 1024, part.size)
                assertArrayEquals(paste, part.substring(1).toByteArray() + last.substring(1).toByteArray())
                first.send(control("""{"inputAck":1}"""))
                first.send(data("!"))
                first.close(4408, null)
                val (next, resume) = messages.receive()
                val resumed = hello(resume)
                assertEquals(initial.getString("client"), resumed.getString("client"))
                assertEquals(2L, resumed.getLong("seq"))
                assertEquals(4L, resumed.getLong("cursor"))
                assertEquals(last, messages.receive().second)
                next.send(data("partial"))
                next.close(4404, null)
                running.join()
                assertFalse(link.connected)
                assertFalse(link.input("exit"))
                assertEquals(listOf("old" to true, "!" to false), drawn)
            }
        } finally {
            client.reset()
            host.shutdown()
        }
    }

    private fun hello(frame: ByteString): JSONObject {
        assertEquals(0, frame[0].toInt())
        val hello = JSONObject(frame.substring(1).utf8()).getJSONObject("hello")
        assertEquals("raw", hello.getString("mode"))
        return hello
    }
}
