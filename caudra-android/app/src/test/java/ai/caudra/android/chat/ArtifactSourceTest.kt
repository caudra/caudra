package ai.caudra.android.chat

import ai.caudra.android.network.Credentials
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerStore
import java.io.IOException
import java.util.Base64
import java.util.concurrent.ConcurrentLinkedQueue
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec
import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

private const val HASH = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
private const val NODE = "node_00000000000000000000000001"
private const val HTML = "text/html; charset=utf-8"
private const val CSP = "Content-Security-Policy"
private const val HTML_POLICY = "sandbox allow-scripts; default-src 'none'; script-src https: 'unsafe-inline'; " +
    "style-src https: 'unsafe-inline'; img-src https: data:; connect-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'"
private const val SVG_POLICY = "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:"
private const val HUB_POLICY = "sandbox allow-scripts allow-popups allow-modals allow-downloads; frame-ancestors 'self'"
private val token = "A".repeat(43)
private val ticket = "x".repeat(43)
private val frame = "/f/self/media/$HASH/frame?ticket=$ticket"

private fun fields() = JSONObject("""{"media":{"sha256":"$HASH","bytes":5},"title":"Preview","bytes":5}""")
private fun page() = MockResponse().setBody("hello").setHeader("Content-Type", HTML).addHeader(CSP, HTML_POLICY).addHeader(CSP, HUB_POLICY)

class ArtifactSourceTest {
    @Test fun onlyStructuredResultsOpenTheBatchAndHostedSnippet() {
        val result = JSONObject().put("HtmlRender", fields())
        val output = JSONObject("""{"Batch":{"entries":[{"tool":"code","output":{"Code":{"calls":[{"hosted":{"tool":"render.html","output":$result}}]}}}]}}""")
        val call = ToolCall("c", "Batch", "other", ToolStatus.Done, body = toolBody(output), hints = CardHints.parse(JSONObject().put("collapsed", true)))
        assertEquals(true, call.opensByDefault())
        val batch = call.body as ToolBody.Calls
        val nested = (batch.calls.single().body as ToolBody.Snippet).calls.single()
        assertEquals(toolBody(result), nested.body)
        assertEquals("Interactive HTML", nested.heading())
        assertEquals(false, toolBody(result.put("Plain", "extra")).hasArtifact())
        assertEquals(false, toolBody(JSONObject().put("Markdown", JSONObject().put("text", "<script>run()</script>"))).hasArtifact())
    }

    @Test fun acceptsOnlyTypedRenderMetadata() {
        fun html(value: JSONObject) = artifactSource("HtmlRender", value)
        assertEquals(ArtifactSource(HASH, 5, "Preview", false, null), html(fields()))
        val svg = fields().put("title", JSONObject.NULL).put("display", "inline").put("view_box", JSONArray("[-2,1.5,8,4]"))
        assertEquals(ArtifactSource(HASH, 5, "SVG", true, 2f), artifactSource("SvgRender", svg))
        assertNull(html(svg))
        assertNull(html(fields().apply { remove("title") }))
        assertNull(artifactSource("Image", fields()))
        assertNull(artifactSource("SvgRender", fields()))
        for (box in listOf("[0,0,1]", "[0,0,1,1,1]", "[0,0,0,1]", "[0,0,1,-1]", "[0,\"0\",1,1]", "[0,0,1e100,1]")) {
            assertNull(artifactSource("SvgRender", svg.put("view_box", JSONArray(box))))
        }
        for ((key, value) in listOf("display" to "popup", "title" to false, "path" to "file", "bytes" to 6, "bytes" to "5")) {
            assertNull(html(fields().put(key, value)))
        }
        for ((key, value) in listOf("sha256" to HASH.uppercase(), "bytes" to "5", "width" to -1, "url" to frame)) {
            assertNull(html(fields().apply { getJSONObject("media").put(key, value) }))
        }
        for (size in listOf(0, 2 * 1024 * 1024 + 1)) {
            assertNull(html(fields().put("bytes", size).apply { getJSONObject("media").put("bytes", size) }))
        }
    }

    @Test fun provesBothRequestsAndSpendsEachTicketOnceWithoutCredentials() = withServer {
        val svg = "/f/$NODE/media/$HASH/svg-frame?ticket=${"y".repeat(43)}"
        val instance = "&instance=one%2Ftwo+three"
        val query = "in_session=a%26b"
        val linked = "$query&session=a%26b"
        val image = source.copy(svg = true, aspectRatio = 2f)
        for (url in listOf(frame, svg, svg.replace('y', 'z') + instance)) {
            val local = url == frame
            val node = if (local) SELF_NODE else NODE
            val path = if (local) "frame" else "svg-frame"
            val reply = if (local) page() else page().setHeader("Content-Type", "image/svg+xml").setHeader(CSP, "$SVG_POLICY, $HUB_POLICY")
            assertArrayEquals("hello".toByteArray(), fetch(url, reply, if (local) source else image, node))
            val mint = requests.remove()
            assertEquals("POST", mint.method)
            assertEquals(1, mint.sequenceNumber)
            assertEquals("/api/n/$node/media/$HASH/$path-ticket?${if (local) query else linked}", mint.path)
            assertEquals("Bearer $token", mint.getHeader("Authorization"))
            val get = requests.remove()
            assertEquals("GET", get.method)
            assertEquals("$url&${if (local || url.endsWith(instance)) query else linked}", get.path)
            assertNull(get.getHeader("Authorization"))
            assertNull(get.getHeader("Cookie"))
            assertEquals(1, get.sequenceNumber)
        }
        assertEquals(0, requests.size)
    }

    @Test fun rejectsUnscopedTicketsBeforeRedemption() = withServer {
        for (url in listOf(
            origin + frame, frame.replace("self", NODE), frame.replace(HASH, "a".repeat(64)), frame.replace("frame", "svg-frame"),
            frame.dropLast(1), "$frame#fragment", "$frame&session=other", "$frame&instance=other", "$frame&ticket=$ticket",
        )) {
            assertThrows(IllegalArgumentException::class.java) { fetch(url) }
            assertEquals("POST", requests.remove().method)
            assertEquals(0, requests.size)
        }
    }

    @Test fun rejectsChangedOrUnprotectedBytesAndDropsServerErrors() = withServer {
        for (response in listOf(
            page().setResponseCode(206), page().setBody("other"), page().setBody("less"), page().setChunkedBody("longer", 2),
            page().setHeader("Content-Type", "image/svg+xml"), page().setHeader(CSP, HUB_POLICY),
            page().setHeader(CSP, HTML_POLICY.replace("allow-scripts", "allow-scripts allow-same-origin")),
        )) assertThrows(IllegalArgumentException::class.java) { fetch(frame, response) }
        val refused = MockResponse().setResponseCode(302).setHeader("Location", frame).setBody(frame)
        val failure = assertThrows(IOException::class.java) { fetch(frame, refused) }
        assertEquals(IOException::class.java, failure.javaClass)
        assertNull(failure.message)
        assertNull(failure.cause)
    }
}

private fun withServer(test: ArtifactServer.() -> Unit) = MockWebServer().use { ArtifactServer(it).test() }

private class ArtifactServer(host: MockWebServer) {
    val origin = host.url("/").toString().dropLast(1)
    val requests = ConcurrentLinkedQueue<RecordedRequest>()
    val source = requireNotNull(artifactSource("HtmlRender", fields()))
    private val server = Server("A".repeat(22), "Desk")
    private val client = ServerClient(object : ServerStore {
        override fun read() = listOf(Credentials(server, token, server.id, token, origin, listOf(origin)))
        override fun write(records: List<Credentials>) = error("Unexpected pairing change")
    })
    @Volatile private var reply = MockResponse()
    @Volatile private var document = MockResponse()

    init {
        host.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                if (request.path == "/auth/challenge") return proof(request)
                requests.add(request)
                return if (request.method == "POST") reply else document
            }
        }
    }

    private fun proof(request: RecordedRequest): MockResponse {
        val nonce = JSONObject(request.body.readUtf8()).getString("nonce")
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(ByteArray(32), mac.algorithm))
        mac.update("caudra pairing proof v1\u0000${server.id}\u0000$origin\u0000".toByteArray())
        mac.update(Base64.getUrlDecoder().decode(nonce))
        val proof = Base64.getUrlEncoder().withoutPadding().encodeToString(mac.doFinal(byteArrayOf(0)))
        return MockResponse().setBody("""{"proof":"$proof"}""")
    }

    fun fetch(url: String, response: MockResponse = page(), artifact: ArtifactSource = source, node: String = SELF_NODE): ByteArray {
        reply = MockResponse().setBody(JSONObject().put("url", url).toString())
        document = response
        return runBlocking { artifact.load(client, server, node, "a&b") }
    }
}
