package ai.caudra.android.network

import ai.caudra.android.review.failure
import ai.caudra.android.spaces.SpaceBlock
import ai.caudra.android.spaces.SpacesApi
import ai.caudra.android.spaces.SpacesModel
import ai.caudra.android.spaces.Written
import java.io.IOException
import java.util.Base64
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.mockwebserver.SocketPolicy
import okio.Buffer
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

private const val SERVER = "gYja-j5OURPp6xatEzXR4Q"
private const val DEVICE = "AAAAAAAAAAAAAAAAAAAAAA"
private const val KEY = "LaWmasF9pRmqPesYucuPqsdaDdHujKyWS43CiPTscb8"
private const val TOKEN = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA"
private const val LOGIN = """{"token":"$TOKEN","pairing":{"server":"$SERVER","device":"$DEVICE","key":"$KEY"}}"""
private const val TICKET = "caudra.ticket.once"

private fun node(index: Int) = JSONObject().put("id", "node_${index.toString().padStart(26, '0')}")
    .put("kind", "remote").put("online", true).put("label", "Machine $index")
    .put("scopes", JSONArray().put("sessions")).put("revoked_at", JSONObject.NULL)

private class MemoryStore : ServerStore {
    private var data = emptyList<String>()
    override fun read() = data.map { Credentials.decode(JSONObject(it)) }
    override fun write(records: List<Credentials>) {
        data = records.map { it.encode().toString() }
    }
}

private fun proof(request: RecordedRequest): MockResponse {
    val challenge = JSONObject(request.body.clone().readUtf8())
    val nonce = Base64.getUrlDecoder().decode(challenge.getString("nonce"))
    val mac = Mac.getInstance("HmacSHA256")
    mac.init(SecretKeySpec(Base64.getUrlDecoder().decode(KEY), mac.algorithm))
    mac.update("caudra pairing proof v1\u0000$SERVER\u0000${request.getHeader("Origin")}\u0000".toByteArray())
    mac.update(nonce)
    val proof = Base64.getUrlEncoder().withoutPadding().encodeToString(mac.doFinal(byteArrayOf(0)))
    return MockResponse().setBody("""{"proof":"$proof"}""")
}

class ServerClientTest {
    private val host = MockWebServer()
    private val store = MemoryStore()
    private val forgotten = mutableListOf<Server>()
    private val client = ServerClient(store) { forgotten.add(it) }
    private val origin = host.url("/").toString().dropLast(1)
    private val link = "$origin/#code=once"
    private val server = Server(SERVER, "Desk")
    private val tickets = AtomicInteger()
    private val spaceReads = AtomicInteger()
    @Volatile private var challenge: (RecordedRequest) -> MockResponse = ::proof
    @Volatile private var answer: (RecordedRequest) -> MockResponse = { MockResponse().setResponseCode(404) }

    init {
        host.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse = when (request.path) {
                "/auth/login" -> MockResponse().setBody(LOGIN)
                "/auth/challenge" -> challenge(request)
                "/api/info" -> MockResponse().setBody("""{"name":"Desk"}""")
                "/api/addresses" -> MockResponse().setBody("""{"addresses":[]}""")
                "/api/acp/ticket" -> MockResponse().setBody("""{"ticket":"once${tickets.incrementAndGet()}"}""")
                else -> answer(request)
            }
        }
    }

    @After fun close() {
        client.reset()
        host.shutdown()
    }

    private fun take() = requireNotNull(host.takeRequest(2, TimeUnit.SECONDS))

    @Test fun proofMatchesServeAndBindsOriginAndNonce() {
        val at = "http://192.168.1.20:22837"
        val credentials = Credentials.decode(JSONObject(LOGIN), at)
        val proof = "VSnaIG1MzXN8nTFFzEk0vDE7jWrb5tXdF7Mpfd3f8Zk"
        assertTrue(credentials.proves(at, ByteArray(32) { 9 }, proof))
        assertFalse(credentials.proves(origin, ByteArray(32) { 9 }, proof))
        assertFalse(credentials.proves(at, ByteArray(32) { 8 }, proof))
        assertThrows(IOException::class.java) { Credentials.decode(JSONObject(LOGIN.replace(KEY, "bad")), at) }
        assertThrows(IOException::class.java) { Credentials.decode(JSONObject().put("token", TOKEN), at) }
    }

    @Test fun acceptsOnlySignInLinksAndRelativeRequests() {
        val parsed = pairingLink("  https://EXAMPLE.test:443/#code=one%2Duse\n")
        assertEquals("https://example.test", parsed.origin)
        assertEquals("one-use", parsed.code)
        for (link in listOf("https://x/?code=a", "ftp://x/#code=a", "https://x/#code=a&code=b", "https://user@x/#code=a")) {
            assertThrows(IOException::class.java) { pairingLink(link) }
        }
        for (path in listOf("//other/x", "https://other", "/\\other/x", "/api#fragment")) {
            assertThrows(IllegalArgumentException::class.java) { relativeUrl(origin, path) }
        }
        val addresses = JSONArray("""[{"kind":"connect","url":"https://hub"},{"kind":"tailscale","url":"http://tail"},
            {"kind":"direct","url":"http://lan"},{"kind":"direct","url":"http://user@host"}]""")
        assertEquals(listOf("http://lan", "http://tail", "https://hub"), routes(addresses, "https://hub"))
    }

    @Test fun pairingStoresOnlyAfterProofAndConfinesToken() = runBlocking {
        assertEquals(server, client.pair(link))
        val login = take()
        assertEquals("/auth/login", login.path)
        assertNull(login.getHeader("Authorization"))
        val body = JSONObject(login.body.readUtf8())
        assertTrue(body.getBoolean("pairing"))
        assertEquals("once", body.getString("code"))
        val nonces = mutableSetOf<String>()
        for (path in listOf("/api/info", "/api/addresses")) {
            val probe = take()
            assertNull(probe.getHeader("Authorization"))
            assertEquals("/auth/challenge", probe.path)
            assertEquals(origin, probe.getHeader("Origin"))
            assertTrue(nonces.add(JSONObject(probe.body.readUtf8()).getString("nonce")))
            val authenticated = take()
            assertEquals(path, authenticated.path)
            assertEquals(origin, authenticated.getHeader("Origin"))
            assertEquals("Bearer $TOKEN", authenticated.getHeader("Authorization"))
        }
        assertEquals(listOf(server), ServerClient(store).servers())
        assertEquals(origin, client.lastOrigin(server))
        client.forget(server)
        assertNull(client.lastOrigin(server))
        assertTrue(ServerClient(store).servers().isEmpty())
        assertEquals(listOf(server), forgotten)
    }

    @Test fun pushSetupUsesTheProvedConnectionWhileTheCallingThreadIsBusy() = runBlocking {
        client.pair(link)
        repeat(host.requestCount) { take() }
        answer = { MockResponse().setBody("{}") }
        val path = "/api/push/vapid"
        val pending = async(start = CoroutineStart.UNDISPATCHED) { client.request(server, "GET", path) }
        val challenge = take()
        assertEquals("/auth/challenge", challenge.path)
        assertNull(challenge.getHeader("Authorization"))
        val setup = take()
        assertEquals(path, setup.path)
        assertEquals(challenge.sequenceNumber + 1, setup.sequenceNumber)
        assertEquals("Bearer $TOKEN", setup.getHeader("Authorization"))
        assertEquals("{}", pending.await())
    }

    @Test fun refusedChallengeRedirectAndConnectionReplacementCannotSpendToken() = runBlocking {
        challenge = { MockResponse().setResponseCode(302).setHeader("Location", "$origin/other") }
        assertTrue(runCatching { client.pair(link) }.isFailure)
        challenge = { proof(it).setSocketPolicy(SocketPolicy.DISCONNECT_AT_END) }
        assertTrue(runCatching { client.pair(link) }.isFailure)
        assertTrue(client.servers().isEmpty())
        assertEquals(4, host.requestCount)
        repeat(4) { assertNull(take().getHeader("Authorization")) }
    }

    @Test fun onlyProvedAuthenticatedRefusalCanForgetServer() = runBlocking {
        client.pair(link)
        challenge = { MockResponse().setResponseCode(401) }
        assertTrue(runCatching { client.request(server, "GET", "/api/check") }.isFailure)
        assertEquals(listOf(server), client.servers())
        challenge = ::proof
        answer = { MockResponse().setResponseCode(401) }
        assertTrue(runCatching { client.frameResource(server, origin, "/apps/frame/ticket") { it.code } }.isFailure)
        assertEquals(listOf(server), client.servers())
        assertTrue(forgotten.isEmpty())
        assertTrue(runCatching { client.request(server, "GET", "/api/check") }.isFailure)
        assertTrue(client.servers().isEmpty())
        assertEquals(listOf(server), forgotten)
    }

    @Test fun pinnedRequestsAndStaleTicketsStayLocal() = runBlocking {
        client.pair(link)
        val ticket = JSONObject(client.request(server, "POST", "/api/acp/ticket")).getString("ticket")
        val sent = host.requestCount
        client.reset()
        val listener = object : WebSocketListener() {}
        assertTrue(runCatching { client.socket(server, "/api/acp", listOf("caudra.acp", "caudra.ticket.$ticket"), listener) }.isFailure)
        assertTrue(runCatching { client.request(server, "POST", "/api/apps", expectedOrigin = "http://other") }.isFailure)
        assertEquals(sent, host.requestCount)
    }

    @Test fun incognitoTicketIsBoundToOneNodeAndCannotBeReused() = runBlocking {
        client.pair(link)
        val path = "/api/n/self/incognito"
        val protocols = listOf("caudra.incognito", TICKET)
        val listener = object : WebSocketListener() {}
        answer = { MockResponse().setBody("""{"ticket":"once"}""") }
        client.request(server, "POST", "$path/ticket")
        val sent = host.requestCount
        for (route in listOf("/api/n/other/incognito/connect", "$path/connect")) {
            assertTrue(runCatching { client.socket(server, route, protocols, listener) }.isFailure)
        }
        assertEquals(sent, host.requestCount)
        client.request(server, "POST", "$path/ticket")
        client.socket(server, "$path/connect", protocols, listener).cancel()
        assertTrue(runCatching { client.socket(server, "$path/connect", protocols, listener) }.isFailure)
    }

    @Test fun frameRedemptionOmitsBearerAndLargeAppConflictsRemainReadable() = runBlocking {
        client.pair(link)
        val conflict = JSONObject().put("input", "x".repeat(512 * 1024)).toString()
        answer = { request ->
            if (request.path == "/apps/frame/once" && request.getHeader("Authorization") == null) {
                MockResponse().setBody("document")
            } else MockResponse().setResponseCode(409).setBody(conflict)
        }
        assertEquals("document", client.frameResource(server, origin, "/apps/frame/once") { it.text() })
        val error = runCatching { client.request(server, "POST", "/api/apps/tool/call") }.exceptionOrNull() as ServerError
        assertEquals(409, error.status)
        assertEquals(conflict, error.body)
    }

    @Test fun eventsDrivePaginatedAcpListingWithoutPuttingTokenInSocket() = runBlocking {
        client.pair(link)
        val remote = node(1).getString("id")
        answer = { request ->
            if (request.path == "/api/nodes") {
                MockResponse().setBody(JSONArray().put(node(1)).put(node(2).put("online", false)).toString())
            } else if (request.path == "/api/events") {
                MockResponse().setBody("event: snapshot\ndata: [{\"session\":\"a\",\"state\":{\"blocked\":null}}," +
                    "{\"session\":\"a\",\"node\":\"$remote\",\"state\":\"working\"}]\n\n")
                    .setHeader("Content-Length", 1024 * 1024)
            } else MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
                override fun onMessage(webSocket: WebSocket, text: String) {
                    val rpc = JSONObject(text)
                    val id = rpc.getInt("id")
                    val result = when (rpc.getString("method")) {
                        "initialize" -> {
                            val meta = rpc.getJSONObject("params").getJSONObject("clientCapabilities").optJSONObject("_meta")
                            if (meta?.optInt("caudra/structuredOutput") == 1 && request.path == "/api/acp?node=self") {
                                """{"protocolVersion":1,"agentCapabilities":{"_meta":{"caudra":{"features":["session/list/arrangement"]}}}}"""
                            } else """{"protocolVersion":1}"""
                        }
                        "session/list" -> if (rpc.getJSONObject("params").optString("cursor") == "next") {
                            """{"sessions":[{"sessionId":"b","cwd":"/tmp","_meta":{"caudra":{"space":"spc_b"}}},{"sessionId":"old","_meta":{"caudra":{"archivedAt":"2026-01-01"}}},{"sessionId":"private","_meta":{"caudra":{"incognito":true}}}]}"""
                        } else """{"sessions":[{"sessionId":"a","cwd":"/work/project","title":null,
                            "updatedAt":"1970-01-01T01:00:02.321500+01:00","_meta":{"caudra":{"firstPrompt":"Title","lastReply":"A reply"}}}],"nextCursor":"next"}"""
                        else -> "{}"
                    }
                    webSocket.send("""{"jsonrpc":"2.0","id":$id,"result":$result}""")
                }

                override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                    webSocket.close(1000, null)
                }
            })
        }
        val feed = withTimeout(5_000) { client.updates(server).first { it.live } }
        val rows = requireNotNull(feed.rows)
        assertEquals(listOf("a", "b", "a", "b"), rows.map { it.id })
        assertEquals(listOf(null, "spc_b", null, "spc_b"), rows.map { it.space })
        val first = Session("a", "self", "Title", "project", "A reply", "waiting", 2321, "Desk", "/work/project", hasReply = true)
        assertTrue(requireNotNull(rows.first().waitingSince) > 0)
        assertEquals(first.copy(canArrange = true, blocker = "unknown", waitingSince = rows.first().waitingSince), rows.first())
        assertEquals(first.copy(node = remote, machine = "Machine 1", status = "working"), rows[2])
        val requests = List(host.requestCount) { take() }
        val nodes = requests.single { it.path == "/api/nodes" }
        assertEquals("Bearer $TOKEN", nodes.getHeader("Authorization"))
        val prompts = requests.filter { it.path == "/auth/challenge" }
        assertTrue(prompts.isNotEmpty())
        assertTrue(prompts.all { it.getHeader("Authorization") == null })
        val opened = requests.filter { it.path!!.startsWith("/api/acp?") }
        assertEquals(setOf("/api/acp?node=self", "/api/acp?node=$remote"), opened.map { it.path }.toSet())
        assertTrue(opened.all { it.getHeader("Origin") == origin && it.getHeader("Authorization") == null })
        assertEquals(setOf("caudra.acp, ${TICKET}1", "caudra.acp, ${TICKET}2"),
            opened.map { it.getHeader("Sec-WebSocket-Protocol") }.toSet())
    }

    @Test fun linkedListingSkipsUnreachableOrUnauthorizedMachinesAndDeduplicates() = runTest {
        val nodes = JSONArray().put(node(1)).put(node(1)).put(node(2).put("kind", "local"))
            .put(node(3).put("online", false)).put(node(4).put("scopes", JSONArray().put("terminal")))
            .put(node(5).put("revoked_at", 123)).put(node(6).put("incompatible", true))
            .put(node(7).put("id", "self&session=private"))
        val seen = mutableListOf<String>()
        linkedSessions({ nodes.toString() }) { _, name -> seen.add(name); emptyList() }
        assertEquals(listOf("Machine 1"), seen)
        for (directory in listOf<suspend () -> String>({ throw IOException() }, { "invalid" })) {
            val unknown = linkedSessions(directory) { _, _ -> error("unexpected node") }
            assertTrue(unknown.rows.isEmpty())
            assertNull(unknown.silent)
        }
    }

    @Test fun cleanEventStreamEofDoesNotMakeASuccessfulListingLive() = runBlocking {
        client.pair(link)
        answer = { request ->
            when (request.path) {
                "/api/events" -> MockResponse().setBody("event: snapshot\ndata: [{\"session\":\"a\",\"state\":\"working\"}]\n\n")
                "/api/nodes" -> MockResponse().setBody("[]")
                "/api/acp?node=self" -> MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
                    override fun onMessage(webSocket: WebSocket, text: String) {
                        val id = JSONObject(text).getInt("id")
                        val result = if (id == 1) """{"protocolVersion":1}""" else """{"sessions":[{"sessionId":"a"}]}"""
                        webSocket.send("""{"jsonrpc":"2.0","id":$id,"result":$result}""")
                    }

                    override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                        webSocket.close(1000, null)
                    }
                })
                else -> MockResponse().setResponseCode(404)
            }
        }
        val feed = withTimeout(5_000) { client.updates(server).first { it.revision > 0 } }
        assertFalse(feed.live)
        assertEquals("a", feed.rows?.single()?.id)
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun linkedListingHasOneDeadlineAndKeepsCompletedNodesInServerOrder() = runTest {
        var active = 0
        var peak = 0
        val nodes = JSONArray((1..8).map(::node)).toString()
        val linked = linkedSessions({ nodes }) { id, label ->
            peak = maxOf(peak, ++active)
            try {
                when (label) {
                    "Machine 1" -> awaitCancellation()
                    "Machine 2" -> throw IOException()
                    "Machine 3" -> delay(500)
                    else -> delay(50)
                }
                listOf(Session("session", id, "", "", "", "idle", 0, label))
            } finally {
                active--
            }
        }
        assertEquals(3, peak)
        assertEquals(0, active)
        assertEquals(2_000L, testScheduler.currentTime)
        assertEquals((3..8).map { "Machine $it" }, linked.rows.map { it.machine })
        assertEquals(setOf(node(1), node(2)).map { it.getString("id") }.toSet(), linked.silent)
    }

    @Test fun localTerminalStatusFollowsTheServerListingWithoutChangingItsIdentity() = runTest {
        val terminal = node(1).put("kind", "local")
        val local = terminal.getString("id")
        val remote = node(2).getString("id")
        val states = SessionStates()
        val row = Session("a", "self", "Title", "", "", "idle", 0)
        val other = row.copy(node = remote)
        val rows = listOf(row, other)
        var host: String? = null
        linkedSessions({ JSONArray().put(terminal).put(node(2)).toString() }, { id, online ->
            assertTrue(online)
            host = id
        }) { _, _ -> emptyList() }
        assertEquals(local, host)
        val held = JSONObject().put("session", "a").put("node", local).put("state", "working")
            .put("held_by", JSONObject().put("node", local))
        states.accept("snapshot", JSONArray().put(held).toString())
        assertEquals(listOf(row.copy(status = "working", host = local), other), states.applyTo(rows, host))
        assertEquals(rows, states.applyTo(rows))
        states.accept("status", held.put("state", JSONObject.NULL).toString())
        assertEquals(row.copy(host = local), states.applyTo(rows, host).first())
        assertTrue(states.accept("status", """{"session":"a","node":"self","state":"working"}"""))
        assertEquals(row.copy(status = "working"), states.applyTo(rows, host).first())
        states.accept("status", held.toString())
        states.accept("status", held.put("offline", true).toString())
        assertEquals(listOf(row.copy(status = "unavailable", host = local), other), states.applyTo(rows, host))
        assertEquals(listOf(row.copy(status = "unavailable"), other), states.applyTo(rows, host, online = false))
        states.accept("status", held.put("offline", false).put("held_by", JSONObject().put("node", remote)).toString())
        assertEquals(listOf(row.copy(status = "unavailable"), other), states.applyTo(rows, host))
    }

    @Test fun aClosedSessionTakesItsSpaceFromTheListAndAnOpenOneFromItsStatus() {
        val local = node(1).getString("id")
        val listed = Session("a", "self", "Title", "", "", "idle", 0, space = "spc_b")
        val states = SessionStates()
        states.accept("snapshot", "[]")
        fun shown(node: String, status: String): Session {
            states.accept("status", """{"session":"a","node":"$node",$status}""")
            return states.applyTo(listOf(listed), local).single()
        }
        val inTerminal = """"state":"working","holder":"terminal","held_by":{"node":"$local"}"""
        for ((node, open) in listOf("self" to """"state":"working","holder":"server"""", local to inTerminal)) {
            assertEquals("spc_a", shown(node, """$open,"space":"spc_a"""").space)
            assertNull(shown(node, open).space)
            assertEquals(listed, shown(node, """"state":null,"holder":null,"space":"spc_a""""))
        }
    }

    @Test fun eventsReplaceSnapshotsAndIgnoreUnrelatedUpdates() {
        val source = Buffer().writeUtf8(": keep-alive\r\n\r\nevent: snapshot\r\ndata: [\r\ndata: {\"session\":\"a\",\"state\":\"working\"}]\r\n\r\n" +
            "event: unknown\ndata: {}\n\nevent: status\ndata: {\"session\":\"a\",\"state\":\"done\"}\n\nevent: snapshot\ndata: []\n\nevent: renew\ndata: {}\n\n")
        val states = SessionStates()
        val row = Session("a", "self", "Title", "", "", "idle", 0)
        val seen = mutableListOf<String>()
        assertTrue(readEvents(source) { name, data ->
            if (states.accept(name, data)) seen += states.applyTo(listOf(row)).single().status
        })
        assertEquals(listOf("working", "finished", "idle"), seen)
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun statusAndTodoBurstsReuseTheListingAndTrackTheFirstWait() = runTest {
        val states = SessionStates { testScheduler.currentTime }
        val row = Session("a", "self", "Title", "", "", "idle", 0)
        val feeds = mutableListOf<SessionFeed>()
        var lists = 0
        backgroundScope.launch { states.watch({ lists++; SessionListing(listOf(row)) }, feeds::add) }
        states.accept("snapshot", "[]")
        states.accept("sessions", "{}")
        runCurrent()
        advanceTimeBy(500)
        assertEquals(SessionFeed(listOf(row), true, 1), feeds.single())
        val waiting = JSONObject("""{"session":"a","state":{"blocked":"auth"},"mode":"plan"}""")
        states.accept("status", waiting.toString())
        advanceTimeBy(200)
        repeat(50) { index ->
            val todos = JSONObject("""{"first":0,"done":0,"cancelled":0,"total":1,"focus":0,"items":[{"text":"Step $index","status":"in_progress"}]}""")
            states.accept("status", waiting.put("todos", todos).toString())
        }
        advanceTimeBy(500)
        val current = requireNotNull(feeds.last().rows).single()
        assertEquals("Step 49", current.progress?.current?.text)
        assertEquals(row.copy(status = "waiting", waitingSince = 500, mode = "plan", blocker = "auth", progress = current.progress), current)
        states.accept("status", """{"session":"a","state":{"blocked":"secret"}}""")
        runCurrent()
        assertEquals(row.copy(status = "waiting", waitingSince = 1200, blocker = "secret"), feeds.last().rows?.single())
        states.accept("status", """{"session":"a","state":{"blocked":"provider"}}""")
        advanceTimeBy(500)
        assertEquals("provider", feeds.last().rows?.single()?.blocker)
        for ((state, label) in listOf("working" to "working", "error" to "failed", "done" to "finished", "idle" to "idle")) {
            states.accept("status", """{"session":"a","state":"$state"}""")
            advanceTimeBy(500)
            assertEquals(SessionFeed(listOf(row.copy(status = label)), true, 1), feeds.last())
        }
        assertEquals(1, lists)
        states.accept("status", """{"session":"new","state":"working"}""")
        advanceTimeBy(500)
        assertEquals(2, lists)
        states.accept("status", """{"session":"new","state":"working","saved":true}""")
        advanceTimeBy(500)
        assertEquals(3, lists)
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun movedLocalHolderRelistsWithoutAffectingTheSameIdOnAnotherMachine() = runTest {
        val local = node(1).getString("id")
        val remote = node(2).getString("id")
        val row = Session("a", "self", "Title", "", "", "idle", 0)
        val other = row.copy(node = remote)
        val states = SessionStates()
        val feeds = mutableListOf<SessionFeed>()
        backgroundScope.launch { states.watch({ SessionListing(listOf(row, other), local) }, feeds::add) }
        val held = """{"session":"a","node":"$local","held_by":{"node":"$local"},"state":"working"}"""
        states.accept("snapshot", """[$held,{"session":"a","node":"$remote","state":"error"}]""")
        advanceTimeBy(500)
        val terminal = row.copy(status = "working", host = local)
        val failed = other.copy(status = "failed")
        assertEquals(SessionFeed(listOf(terminal, failed), true, 1), feeds.last())
        states.accept("status", """{"session":"a","node":"self","state":"done"}""")
        advanceTimeBy(500)
        assertEquals(SessionFeed(listOf(row.copy(status = "finished"), failed), true, 2), feeds.last())
        states.accept("status", held)
        advanceTimeBy(500)
        assertEquals(SessionFeed(listOf(terminal, failed), true, 3), feeds.last())
        states.accept("status", """{"session":"a","node":"$remote","state":"idle"}""")
        advanceTimeBy(500)
        assertEquals(SessionFeed(listOf(terminal, other), true, 3), feeds.last())
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun aLostStreamKeepsTheLastActivityUntilTheNextSnapshot() = runTest {
        val local = node(1).getString("id")
        val row = Session("a", "self", "Title", "", "", "idle", 0)
        val states = SessionStates { 7 }
        val feeds = mutableListOf<SessionFeed>()
        backgroundScope.launch { states.watch({ SessionListing(listOf(row), local) }, feeds::add) }
        states.accept("snapshot", """[{"session":"a","node":"$local","held_by":{"node":"$local"},"state":{"blocked":"question"},"mode":"build"}]""")
        advanceTimeBy(500)
        val asking = row.copy(status = "waiting", host = local, blocker = "question", waitingSince = 7, mode = "build")
        assertEquals(SessionFeed(listOf(asking), true, 1), feeds.last())
        states.disconnected()
        runCurrent()
        assertEquals(SessionFeed(listOf(asking), false, 1), feeds.last())
        assertFalse(states.accept("status", """{"session":"a","state":"working"}"""))
        states.accept("snapshot", "[]")
        runCurrent()
        assertEquals(SessionFeed(listOf(row), false, 1), feeds.last())
        advanceTimeBy(500)
        assertEquals(SessionFeed(listOf(row), true, 2), feeds.last())
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun rowsFromBeforeStandInUntilTheHubAndItsNodesAnswer() = runTest {
        val remote = node(1).getString("id")
        val silent = node(2).getString("id")
        val row = Session("a", "self", "Title", "", "", "idle", 0)
        val far = row.copy(node = remote)
        val mute = row.copy(node = silent)
        val gone = row.copy(node = node(3).getString("id"))
        val before = listOf(row.copy(title = "Old", status = "working", host = "node"), far.copy(status = SAVED), mute.copy(status = SAVED), gone)
        val states = SessionStates(before)
        val feeds = mutableListOf<SessionFeed>()
        backgroundScope.launch {
            states.watch({ hub ->
                hub(listOf(row))
                delay(1_000)
                SessionListing(listOf(row, far), silent = setOf(silent))
            }, feeds::add)
        }
        states.accept("snapshot", "[]")
        runCurrent()
        assertEquals(SessionFeed(listOf(row.copy(status = "working", host = "node"), far.copy(status = SAVED), mute.copy(status = SAVED), gone), false, 0), feeds.last())
        advanceTimeBy(1_001)
        assertEquals(SessionFeed(listOf(row, far, mute), true, 1), feeds.last())
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun changesDoNotCutARunningListingShortAndFailuresAreRetriedSoon() = runTest {
        val row = Session("a", "self", "Title", "", "", "idle", 0)
        val states = SessionStates()
        val feeds = mutableListOf<SessionFeed>()
        var lists = 0
        backgroundScope.launch {
            states.watch({
                if (++lists == 1) throw IOException()
                delay(300)
                SessionListing(listOf(row.copy(title = "Title $lists")))
            }, feeds::add)
        }
        states.accept("snapshot", """[{"session":"a","state":"working"}]""")
        runCurrent()
        assertEquals(SessionFeed(null, false, 0), feeds.last())
        advanceTimeBy(501)
        repeat(20) {
            states.accept("sessions", "{}")
            advanceTimeBy(20)
        }
        assertEquals(SessionFeed(listOf(row.copy(title = "Title 2", status = "working")), true, 1), feeds.last())
        advanceTimeBy(500)
        assertEquals(3, lists)
        assertEquals("Title 3", feeds.last().rows?.single()?.title)
        advanceTimeBy(5_000)
        assertEquals(3, lists)
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun aDeadAddressCostsAHeadStartAndTheFirstProofWins() = runTest {
        val tried = mutableListOf<String>()
        suspend fun reach(vararg origins: String) = firstToAnswer(origins.toList()) { origin ->
            tried += origin
            when (origin) {
                "dead" -> awaitCancellation()
                "refused" -> throw IOException(origin)
                "slow" -> delay(600)
            }
            origin
        }
        assertEquals("last", reach("last", "other"))
        assertEquals(listOf("last"), tried)
        assertEquals("near", reach("dead", "near"))
        assertEquals(500L, testScheduler.currentTime)
        assertEquals("near", reach("refused", "near"))
        assertEquals(500L, testScheduler.currentTime)
        assertEquals("slow", reach("slow", "dead"))
        assertEquals(1_100L, testScheduler.currentTime)
        assertEquals("refused", runCatching { reach("refused", "refused") }.exceptionOrNull()?.message)
    }

    @Test fun aSlowAddressIsNotReplacedOnceItWasFound() = runTest {
        val tried = mutableListOf<String>()
        val found = firstToAnswer(listOf("slow", "other"), headStart = null) {
            tried += it
            delay(5_000)
            it
        }
        assertEquals("slow", found)
        assertEquals(listOf("slow"), tried)
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun aLinkedMachineThatDidNotAnswerIsAskedAgainWithoutAnEvent() = runTest {
        val states = SessionStates()
        val row = Session("s", "node", "Linked", "", "", "idle", 0)
        val feeds = mutableListOf<SessionFeed>()
        var lists = 0
        backgroundScope.launch {
            states.watch({ if (++lists < 3) SessionListing(emptyList(), silent = setOf("node")) else SessionListing(listOf(row)) }, feeds::add)
        }
        advanceTimeBy(5_000)
        assertEquals(3, lists)
        assertEquals("Linked", feeds.last().rows?.single()?.title)
        advanceTimeBy(300_000)
        assertEquals(3, lists)
    }

    @Test fun aProvedConnectionIsUsedAgainForReadsButNeverForChanges() = runBlocking {
        client.pair(link)
        var taken = 0
        fun sent() = List(host.requestCount - taken) { take() }.also { taken += it.size }.map { it.path }
        sent()
        val challenge = "/auth/challenge"
        answer = { MockResponse().setBody("{}") }
        repeat(2) { client.request(server, "GET", "/api/check") }
        client.request(server, "POST", "/api/acp/ticket")
        assertEquals(listOf(challenge, "/api/check", "/api/check", "/api/acp/ticket"), sent())
        repeat(2) { client.request(server, "POST", "/api/change") }
        assertEquals(listOf(challenge, "/api/change", challenge, "/api/change"), sent())
        client.reset()
        client.request(server, "GET", "/api/check")
        assertEquals(listOf(challenge, "/api/check"), sent())
    }

    @Test fun aKeptConnectionThatDiedIsReplacedByAProvedOne() = runBlocking {
        client.pair(link)
        answer = { MockResponse().setBody("{}").setSocketPolicy(SocketPolicy.DISCONNECT_AT_END) }
        repeat(3) { assertEquals("{}", client.request(server, "GET", "/api/check")) }
        val requests = List(host.requestCount) { take() }
        assertTrue(requests.filter { it.getHeader("Authorization") != null }.all { it.sequenceNumber == 1 })
    }

    /** Follows a stream that tells `events` until `clocks` reads `expected`. */
    private suspend fun <T> told(events: String, clocks: StateFlow<T>, expected: T) = coroutineScope {
        answer = { MockResponse().setBody(events + "event: sessions\ndata: {}\n\n") }
        val following = launch { client.updates(server).collect {} }
        withTimeoutOrNull(5_000) { clocks.first { it == expected } }
        following.cancelAndJoin()
        assertEquals(expected, clocks.value)
    }

    @Test fun appClocksFollowSnapshotsChangesAndRemovalsAcrossReset() = runBlocking {
        client.pair(link)
        val clocks = client.appClocks(server)
        val snapshot = "event: apps\ndata: [{\"app\":\"one\",\"revision\":\"v1\",\"state_clock\":1}]\n\n"
        told(snapshot, clocks, mapOf("one" to AppClock("v1", 1)))
        told("event: apps_changed\ndata: {\"app\":\"one\",\"revision\":\"v1\",\"state_clock\":1,\"activity_clock\":2,\"health_clock\":3}\n\n",
            clocks, mapOf("one" to AppClock("v1", 1, 2, 3)))
        told("event: apps_changed\ndata: {\"app\":\"two\",\"revision\":\"v2\",\"state_clock\":5}\n\n" +
            "event: apps_changed\ndata: {\"app\":\"one\",\"revision\":null,\"state_clock\":null}\n\n",
            clocks, mapOf("one" to AppClock(null, null), "two" to AppClock("v2", 5)))
        told(snapshot, clocks, mapOf("one" to AppClock("v1", 1)))
        client.reset()
        assertTrue(clocks.value.isEmpty())
        assertSame(clocks, client.appClocks(server))
        told(snapshot, clocks, mapOf("one" to AppClock("v1", 1)))
        client.forget(server)
        assertTrue(clocks.value.isEmpty())
        assertNotSame(clocks, client.appClocks(server))
    }

    @Test fun computerClocksFollowTheStreamAndAreForgottenWithIt() = runBlocking {
        client.pair(link)
        val clocks = client.computerClocks(server)
        told("event: computers\ndata: {\"node\":\"self\",\"clock\":4}\n\n" +
            "event: computers\ndata: {\"node\":\"linked\",\"clock\":2}\n\nevent: computers\ndata: {\"node\":7}\n\n",
            clocks, mapOf("self" to 4L, "linked" to 2L))
        client.reset()
        assertTrue(clocks.value.isEmpty())
        assertSame(clocks, client.computerClocks(server))
        client.forget(server)
        assertNotSame(clocks, client.computerClocks(server))
    }

    /** Opens a stream that tells `events` to `spaces`, whose reads find them `used`, until `seen`. */
    private suspend fun follow(spaces: SpacesModel, events: String, used: Boolean, seen: () -> Boolean) = coroutineScope {
        answer = { request ->
            when (request.path) {
                "/api/events" -> MockResponse().setBody("event: snapshot\ndata: []\n\n$events").setHeader("Content-Length", 1024 * 1024)
                "/api/spaces" -> MockResponse().setBody("""{"revision":4,"used":$used,"spaces":[]}""").also { spaceReads.incrementAndGet() }
                else -> MockResponse().setResponseCode(404)
            }
        }
        val following = listOf(launch { spaces.watch() }, launch { client.updates(server).collect {} })
        withTimeout(5_000) { while (!seen()) delay(1) }
        following.forEach { it.cancelAndJoin() }
        client.reset()
    }

    @Test fun spacesAreFetchedOnceTheHubAnnouncesThem() = runBlocking {
        client.pair(link)
        val revision = client.spacesRevision(server)
        val announced = "event: spaces\ndata: {\"revision\":4}\n\n"
        fun opened() = SpacesModel(SpacesApi(client, server), revision)
        val spaces = opened()
        follow(spaces, "", used = true) { revision.value == 0L }
        assertNull(revision.value)
        assertEquals(0, spaceReads.get())
        follow(spaces, announced, used = true) { spaces.tree != null }
        assertEquals(1, spaceReads.get())
        val again = opened()
        follow(again, announced, used = true) { again.tree != null }
        assertEquals(2, spaceReads.get())
    }

    @Test fun aStreamThatNamesNoSpacesHasUsedOnesReadAgain() = runBlocking {
        client.pair(link)
        val revision = client.spacesRevision(server)
        val spaces = SpacesModel(SpacesApi(client, server), revision)
        follow(spaces, "event: spaces\ndata: {\"revision\":4}\n\n", used = true) { spaces.tree != null }
        follow(spaces, "", used = false) { spaces.tree?.used == false }
        assertEquals(2, spaceReads.get())
        follow(spaces, "", used = false) { revision.value == 0L }
        assertEquals(2, spaceReads.get())
    }

    @Test fun aSpaceChangeSendsItsRevisionOnce() = runBlocking {
        client.pair(link)
        val spaces = SpacesModel(SpacesApi(client, server), client.spacesRevision(server))
        val block = SpaceBlock("spc_a", "shell", """{"item":"shell"}""")
        val sent = CopyOnWriteArrayList<String>()
        fun asked() = sent.toList().also { sent.clear() }
        fun hub(reply: (RecordedRequest) -> MockResponse) {
            answer = {
                sent += listOfNotNull(it.method, it.path, it.getHeader("If-Match"), it.body.clone().readUtf8()).joinToString(" ").trim()
                reply(it)
            }
        }
        fun hubAt(revision: Int) = hub {
            when {
                it.method == "GET" -> MockResponse().setBody("""{"revision":$revision,"used":true,"spaces":[]}""")
                it.getHeader("If-Match") == "\"$revision\"" -> MockResponse().setBody("""{"revision":$revision,"change":null,"removed":["browser:*"]}""")
                else -> MockResponse().setResponseCode(412).setBody("""{"error":"This space changed.","kind":"stale_revision"}""")
            }
        }
        val read = "GET /api/spaces"
        fun allow(revision: Int, query: String = "") = """POST /api/spaces/spc_a/allow$query "$revision" {"item":"shell"}"""

        hubAt(4)
        val preview = spaces.preview(block)
        assertEquals(Written(4, null, listOf("browser:*")), preview)
        assertEquals(listOf(read, allow(4, "?preview=true")), asked())

        hubAt(5)
        val stale = runCatching { spaces.change { allow(block, preview.revision) } }.exceptionOrNull()!!
        assertEquals("This space changed.", failure(stale))
        assertEquals(listOf(allow(4), read), asked())
        assertEquals(5L, spaces.tree?.revision)

        hub { MockResponse().setSocketPolicy(SocketPolicy.DISCONNECT_AFTER_REQUEST) }
        val lost = runCatching { spaces.change { allow(block, 5) } }.exceptionOrNull()!!
        assertEquals("Could not confirm the change. Refresh the spaces before you try again.", failure(lost))
        assertEquals(listOf(allow(5)), asked())

        hubAt(5)
        assertEquals(5, spaces.change { allow(block, 5) }.revision)
        assertEquals(listOf(allow(5), read), asked())

        fun patch(body: String) = """PATCH /api/spaces/spc_a "5" $body"""
        spaces.change { pause("spc_a", true, 5) }
        spaces.change { limit("spc_a", JSONObject("""{"effort":"low"}"""), 5) }
        assertEquals(listOf(patch("""{"paused":true}"""), read, patch("""{"limits":{"effort":"low"}}"""), read), asked())
    }

    @Test fun aCallMayBoundHowLongTheServerStaysSilent() = runBlocking {
        client.pair(link)
        answer = { MockResponse().setBody("{}").setHeadersDelay(3, TimeUnit.SECONDS) }
        val failure = runCatching { client.request(server, "GET", "/api/slow", readSeconds = 1) }.exceptionOrNull()
        assertTrue(failure is IOException)
        assertEquals("{}", client.request(server, "GET", "/api/slow", readSeconds = 30))
    }

    @Test fun immediateResumeCancelsTheOldConnectionWithoutClosingItsReplacement() = runBlocking {
        client.pair(link)
        val started = CompletableDeferred<Unit>()
        answer = {
            started.complete(Unit)
            MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE)
        }
        withTimeout(5_000) {
            val old = async { runCatching { client.request(server, "GET", "/api/events") } }
            started.await()
            client.suspendNetwork()
            client.resumeNetwork()
            assertEquals("Desk", JSONObject(client.request(server, "GET", "/api/info")).getString("name"))
            assertTrue(old.await().exceptionOrNull() is IOException)
        }
    }

    @Test fun suspensionBlocksNewWorkAndInvalidatesEarlierTicketsUntilExplicitResume() = runBlocking {
        client.pair(link)
        client.request(server, "POST", "/api/acp/ticket")
        val sent = host.requestCount
        val listener = object : WebSocketListener() {}
        val protocols = listOf("caudra.acp", "${TICKET}1")
        client.suspendNetwork()
        client.reset()
        assertTrue(runCatching { client.pair(link) }.exceptionOrNull() is IOException)
        assertTrue(runCatching { client.request(server, "GET", "/api/info") }.exceptionOrNull() is IOException)
        assertTrue(runCatching { client.socket(server, "/api/acp", protocols, listener) }.exceptionOrNull() is IOException)
        client.resumeNetwork()
        assertTrue(runCatching { client.socket(server, "/api/acp", protocols, listener) }.exceptionOrNull() is IOException)
        assertEquals(sent, host.requestCount)
        assertEquals("Desk", JSONObject(client.request(server, "GET", "/api/info")).getString("name"))
    }
}
