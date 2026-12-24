package ai.caudra.android.chat

import ai.caudra.android.workspace.Place
import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancel
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runTest
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val NODE = "node_0123456789abcdefghjkmnpqrs"
private const val PATH = "/api/n/$NODE/incognito"
private const val NODES = """[{"id":"$NODE","kind":"remote","online":true,"scopes":["sessions"],
    "instances":[{"policy":{"paused":false,"allow_new_sessions":true}}]}]"""
private const val PROJECTS = """[{"id":"p","root":"/project","name":"app"}]"""
private const val PROTOCOL = "caudra.incognito"
private const val ASK = """{"type":"permission","id":"1","tool":"read","detail":"file:\n\t[\"a\"]"}"""
private const val DONE = """{"type":"done","answer":"final"}"""
private val target = Place("app", "/project", "p", node = NODE)

private class PrivateSocket(val listener: WebSocketListener) : WebSocket {
    val sent = mutableListOf<JSONObject>()
    var cancelled = false
    var writable = true

    override fun request(): Request = Request.Builder().url("http://localhost/").build()
    override fun queueSize() = 0L
    override fun send(text: String): Boolean {
        if (!writable) return false
        sent += JSONObject(text)
        return true
    }
    override fun send(bytes: ByteString) = false
    override fun close(code: Int, reason: String?) = false
    override fun cancel() { cancelled = true }

    fun open(protocol: String = PROTOCOL) {
        val response = Response.Builder().request(request()).protocol(Protocol.HTTP_1_1).code(101).message("")
            .header("Sec-WebSocket-Protocol", protocol).build()
        listener.onOpen(this, response)
    }

    fun push(text: String) = listener.onMessage(this, text)
}

private const val CATALOG = """{"defaultModel":"a/one","models":[
    {"id":"a/one","name":"One","providerName":"A","efforts":["low","high"],"defaultEffort":"low"},{"id":"b/two","name":"Two","providerName":"B","efforts":["max"]}]}"""

private class PrivateServer(
    private val scope: TestScope, access: PrivateAccess = PrivateAccess(PRIVATE_TEXT), choices: StartChoices = memoryChoices(), models: ModelCatalog? = null,
) {
    val requests = mutableListOf<String>()
    val sockets = mutableListOf<PrivateSocket>()
    var projects = PROJECTS
    var nodes = NODES
    var ticket: suspend () -> String = { """{"ticket":"once"}""" }
    val chat = PrivateChat(PrivateStart(target, access, models), choices, scope.backgroundScope, ::request, ::connect)
    val state get() = chat.state.value
    val calls get() = state.turns.last().entries.filterIsInstance<ToolCall>()

    fun rows() = state.turns.last().entries.map {
        when (it) {
            is Message -> "${it.role}: ${it.text}"
            is ToolCall -> it.summary().run { "$tone: ${listOfNotNull(verb, target.ifEmpty { null }).joinToString(" ")}" }
            is Compaction, is Notices -> it.key
        }
    }

    private suspend fun request(method: String, path: String): String {
        requests += "$method $path"
        return when (path) {
            "/api/nodes" -> nodes
            "/api/n/$NODE/projects" -> projects
            "$PATH/ticket" -> ticket()
            else -> throw AssertionError(path)
        }
    }

    private suspend fun connect(path: String, protocols: List<String>, listener: WebSocketListener): WebSocket {
        assertEquals("$PATH/connect", path)
        assertEquals(listOf(PROTOCOL, "caudra.ticket.once"), protocols)
        return PrivateSocket(listener).also { sockets += it }
    }

    fun submit(question: String = "question") {
        chat.draft(question)
        chat.send()
        scope.testScheduler.runCurrent()
    }

    fun ask(question: String = "question"): PrivateSocket {
        submit(question)
        return sockets.last().also { it.open() }
    }
}

class PrivateChatTest {
    @Test fun exactNodeAndCapabilityVersionOnly() = runTest {
        assertEquals(PrivateAccess(PRIVATE_TEXT), privateAccess(target) { assertEquals("$PATH?versions", it); """{"version":1}""" })
        assertEquals(PrivateAccess(PRIVATE_STEPS, yolo = false), privateAccess(target) { """{"version":1,"versions":[1,2],"yolo":false}""" })
        assertEquals(PrivateAccess(PRIVATE_TEXT), privateAccess(target) { """{"version":1,"versions":[1,3]}""" })
        for (reply in listOf("{}", "{version:1}", """{"version":"1"}""", """{"version":1,"versions":[3]}""", """{"version":1} {}""", "[".repeat(32_768))) {
            assertNull(privateAccess(target) { reply })
        }
        assertNull(privateAccess(target) { throw IOException() })
        try {
            privateAccess(target) { throw CancellationException() }
            throw AssertionError("Cancellation swallowed")
        } catch (_: CancellationException) {
            Unit
        }
    }

    @Test fun rechecksCheckoutAndNodeBeforeEveryTicket() = runTest {
        val server = PrivateServer(this)
        server.ask().push(DONE)
        assertEquals(listOf("GET /api/nodes", "GET /api/n/$NODE/projects", "POST $PATH/ticket"), server.requests)
        server.projects = PROJECTS.replace("/project", "/moved")
        server.submit()
        assertNotNull(server.state.turns.last().error)
        server.projects = PROJECTS
        server.nodes = "[]"
        server.submit()
        assertFalse(server.state.running)
        assertEquals(1, server.requests.count { it.startsWith("POST") })
        assertEquals(1, server.sockets.size)
    }

    @Test fun onlyCompletedExchangesReachTheNextSocket() = runTest {
        val server = PrivateServer(this)
        server.submit("  first  ")
        val first = server.sockets.single()
        assertTrue(first.sent.isEmpty())
        first.open()
        val body = first.sent.single()
        assertEquals(setOf("version", "question", "cwd", "history"), body.keys().asSequence().toSet())
        assertEquals(1, body.getInt("version"))
        assertEquals("first", body.getString("question"))
        assertEquals(target.root, body.getString("cwd"))
        assertEquals(0, body.getJSONArray("history").length())
        first.push("""{"type":"thinking","text":"look "}""")
        first.push("""{"type":"tool","name":"read"}""")
        first.push("""{"type":"thinking","text":"closer"}""")
        first.push("""{"type":"text","text":"partial"}""")
        first.push("""{"type":"usage","input":3,"output":2,"cost":null}""")
        val rows = listOf("Thought: look ", "Done: Read", "Thought: closer", "Agent: partial")
        assertEquals(rows, server.rows())
        first.push(DONE)
        assertTrue(first.cancelled)
        assertEquals(rows, server.rows())
        assertNull(server.state.turns.single().error)
        server.ask("failed").push("""{"type":"error","message":"refused"}""")
        assertEquals("refused", server.state.turns.last().error)
        server.ask("stopped")
        server.chat.stop()
        val last = server.ask("last")
        val history = last.sent.single().getJSONArray("history")
        assertEquals(1, history.length())
        val pair = history.getJSONObject(0)
        assertEquals(setOf("question", "answer"), pair.keys().asSequence().toSet())
        assertEquals("first", pair.getString("question"))
        assertEquals("final", pair.getString("answer"))
        last.push(DONE)
    }

    private fun session(update: JSONObject) = JSONObject().put("type", "session").put("update", update).toString()

    private fun progress(processed: Long) =
        JSONObject().put("type", "event").put("notification", promptProgress(processed).put("runId", JSONObject.NULL)).toString()

    @Test fun stepsShowPromptProgressToolsAndSeparateMessages() = runTest {
        val server = PrivateServer(this, PrivateAccess(PRIVATE_STEPS))
        val socket = server.ask()
        socket.push(progress(2_500))
        assertEquals(25, server.state.prefill?.percent)
        socket.push(session(chunk("agent_thought_chunk", "look", "m1:thought:0")))
        assertNull(server.state.prefill)
        socket.push(session(chunk("agent_message_chunk", "Reading", "m1")))
        socket.push(session(tool("c", "file_read", "a.kt")))
        assertEquals("Running: Reading a.kt", server.rows().last())
        socket.push(session(result("c", JSONObject("{\"ReadCode\":{\"path\":\"a.kt\",\"start_line\":7,\"lines\":[\"fun main()\"],\"total_lines\":9}}"))
            .put("rawOutput", "x".repeat(1024 * 1024))))
        for (skipped in listOf("""{"type":"later","nested":[{}]}""", """{"type":"session","update":{"sessionUpdate":"later"}}""",
            """{"type":"event","notification":{"event":{"type":"batch_progress"}}}""")) socket.push(skipped)
        socket.push(session(chunk("agent_message_chunk", "Do", "m2")))
        socket.push(session(chunk("agent_message_chunk", "ne", "m2")))
        assertEquals(listOf("Thought: look", "Agent: Reading", "Done: Read a.kt", "Agent: Done"), server.rows())
        assertEquals(listOf("fun main()"), (server.calls.single().body as ToolBody.Read).text.lines)
        socket.push(ASK)
        socket.push("""{"type":"settled","id":"1"}""")
        assertTrue(server.state.permissions.isEmpty())
        socket.push(progress(5_000))
        server.chat.stop()
        assertNull(server.state.prefill)
    }

    private fun tool(id: String, name: String, title: String, input: JSONObject? = null) = JSONObject().put("sessionUpdate", "tool_call")
        .put("toolCallId", id).put("title", title).put("status", "in_progress").put("rawInput", input)
        .put("_meta", JSONObject().put("caudra", JSONObject().put("toolName", name)))

    private fun result(id: String, output: JSONObject) = JSONObject().put("sessionUpdate", "tool_call_update").put("toolCallId", id)
        .put("status", "completed").put("_meta", JSONObject().put("caudra", JSONObject().put("output", output)))

    private fun event(event: JSONObject) =
        JSONObject().put("type", "event").put("notification", JSONObject().put("sessionId", "incognito").put("event", event)).toString()

    @Test fun aSilentRequestShowsItsWaitUntilOutputOrTheTurnsEnd() = runTest {
        val server = PrivateServer(this, PrivateAccess(PRIVATE_STEPS))
        val socket = server.ask()
        val waiting = event(JSONObject("""{"type":"request_wait","wait":{"provider":"Anthropic","model":"m","accepted":true,"elapsed_ms":3000,"slow_after_ms":30000}}"""))
        socket.push(waiting)
        assertEquals("Anthropic", (server.state.wait as RequestWait.Provider).name)
        socket.push(session(chunk("agent_message_chunk", "Hi", "m1")))
        assertNull(server.state.wait)
        socket.push(waiting)
        server.chat.stop()
        assertNull(server.state.wait)
    }

    @Test fun callsShowLiveOutputNestedCallsAndStopWithTheTurn() = runTest {
        val server = PrivateServer(this, PrivateAccess(PRIVATE_STEPS))
        val socket = server.ask()
        socket.push(session(tool("s", "shell", "ls", JSONObject().put("command", "ls -la"))))
        socket.push(event(JSONObject().put("type", "shellOutput").put("toolCallId", "s").put("tail", "one\ntwo").put("lines", 2)))
        assertEquals("ls -la", server.calls.last().script)
        assertEquals("one\ntwo", server.calls.last().output)
        socket.push(session(tool("b", "batch", "2 calls")))
        socket.push(event(JSONObject("{\"type\":\"batch_progress\",\"id\":\"b\",\"index\":0,\"entry\":{\"tool\":\"file_grep\",\"summary\":\"Hello\",\"status\":\"Running\"}}")))
        fun nested() = (server.calls.last().body as ToolBody.Calls).calls.single()
        assertEquals("file_grep" to ToolTone.Running, nested().name to nested().tone)
        server.chat.stop()
        assertTrue(server.state.turns.single().stopped)
        assertEquals(listOf(ToolTone.Cancelled, ToolTone.Cancelled), server.calls.map { it.summary().tone })
        assertEquals(ToolTone.Cancelled, nested().tone)
    }

    @Test fun outputsTheNodeCannotServeAgainShowTheirTextInstead() = runTest {
        val server = PrivateServer(this, PrivateAccess(PRIVATE_STEPS))
        val socket = server.ask()
        val deferred = JSONObject("{\"deferred\":true,\"bytes\":300000,\"handle\":\"h\"}")
        socket.push(session(tool("s", "shell", "ls")))
        socket.push(session(result("s", deferred).put("rawOutput", JSONObject("{\"stdout\":\"one\",\"stderr\":\"\",\"exitCode\":2}"))))
        val shell = server.calls.single()
        assertNull(shell.deferred)
        assertEquals(listOf("one"), (shell.body as ToolBody.Shell).stdout.lines)
        assertEquals(ToolTone.Warning, shell.summary().tone)
        socket.push(session(tool("r", "file_read", "a.kt")))
        socket.push(session(result("r", deferred).put("rawOutput", "text")))
        assertEquals(listOf("text"), (server.calls.last().body as ToolBody.Text).text.lines)
        val image = "A".repeat(5 * 1024 * 1024)
        socket.push(session(tool("i", "view_image", "a.png")))
        socket.push(session(result("i", JSONObject().put("Image", JSONObject().put("text", "[image: a.png]").put("source",
            JSONObject().put("type", "base64").put("media_type", "image/png").put("data", image))))))
        assertEquals(image, ((server.calls.last().body as ToolBody.Media).image as ToolImage.Inline).data)
        assertTrue(server.state.running)
    }

    @Test fun stepsReturnTheMachinesOwnRecordOfFinishedTurns() = runTest {
        val server = PrivateServer(this, PrivateAccess(PRIVATE_STEPS))
        val items = """[{"type":"message","content":[{"text":"a/b","n":1}]}]"""
        val first = server.ask("first")
        val body = first.sent.single()
        assertEquals(setOf("version", "question", "cwd", "items", "chat"), body.keys().asSequence().toSet())
        assertEquals(PRIVATE_STEPS, body.getInt("version"))
        assertEquals(0, body.getJSONArray("items").length())
        first.push("""{"type":"done","answer":"final","items":$items}""")
        assertEquals(listOf("Agent: final"), server.rows())
        server.ask("failed").push("""{"type":"error","message":"refused"}""")
        val last = server.ask("last").sent.single()
        assertEquals(JSONArray(items).toString(), last.getJSONArray("items").toString())
        assertEquals(body.getString("chat"), last.getString("chat"))
    }

    @Test fun choicesReachTheNextQuestionAndPermissionsTheRunningOne() = runTest {
        val stored = mutableMapOf<String, String?>()
        val choices = memoryChoices(stored)
        val server = PrivateServer(this, PrivateAccess(PRIVATE_STEPS, yolo = true), choices, ModelCatalog.parse(JSONObject(CATALOG)))
        val first = server.ask()
        assertTrue(listOf("model", "effort", "yolo").none(first.sent.single()::has))
        server.chat.configure(MODEL_OPTION, "b/two")
        server.chat.configure(EFFORT_OPTION, "max")
        server.chat.configure(MODEL_OPTION, "unlisted")
        assertEquals(1, first.sent.size)
        server.chat.configure(PERMISSIONS_OPTION, "yolo")
        server.chat.configure(PERMISSIONS_OPTION, "yolo")
        server.chat.configure(PERMISSIONS_OPTION, ASK_PERMISSIONS)
        assertEquals(listOf(true, false), first.sent.drop(1).map { assertEquals("yolo", it.getString("type")); it.getBoolean("on") })
        first.push("""{"type":"done","answer":"final","items":[]}""")
        server.submit()
        server.chat.configure(PERMISSIONS_OPTION, "yolo")
        val second = server.sockets.last().also { it.open() }
        assertEquals("b/two", second.sent.first().getString("model"))
        assertEquals("max", second.sent.first().getString("effort"))
        assertFalse(second.sent.first().has("yolo"))
        assertTrue(second.sent.last().getBoolean("on"))
        second.push("""{"type":"done","answer":"final","items":[]}""")
        assertTrue(server.ask().sent.single().getBoolean("yolo"))
        val again = PrivateServer(this, PrivateAccess(PRIVATE_STEPS, yolo = true), choices, ModelCatalog.parse(JSONObject(CATALOG)))
        assertEquals("b/two", again.state.controls?.option(MODEL_OPTION)?.current)
        assertTrue(again.state.yolo)
        assertFalse(choices.controls(NODE, null).elevated)
    }

    @Test fun olderNodesAreNeverSentOptionsTheyDoNotKnow() = runTest {
        val choices = memoryChoices()
        val models = ModelCatalog.parse(JSONObject(CATALOG))
        PrivateServer(this, PrivateAccess(PRIVATE_STEPS, yolo = true), choices, models).chat.run {
            configure(EFFORT_OPTION, "high")
            configure(PERMISSIONS_OPTION, "yolo")
        }
        for (access in listOf(PrivateAccess(PRIVATE_TEXT), PrivateAccess(PRIVATE_STEPS))) {
            val body = PrivateServer(this, access, choices, models).ask().sent.single()
            assertTrue(listOf("effort", "yolo").none(body::has))
        }
        val refused = PrivateServer(this, PrivateAccess(PRIVATE_STEPS, yolo = false), choices, models)
        assertFalse(refused.state.yolo)
        assertEquals("high", refused.ask().sent.single().getString("effort"))
    }

    @Test fun stepsRefuseMalformedAndUnboundedReplies() = runTest {
        val server = PrivateServer(this, PrivateAccess(PRIVATE_STEPS))
        for (message in listOf("[]", "{\"type\":\"later\",\"deep\":" + "[".repeat(32_768), """{"type":"done","answer":" ","items":[]}""", DONE + DONE,
            """{"type":"settled","id":1}""", session(chunk("agent_message_chunk", "x".repeat(1024 * 1024 + 1), "m")))) {
            val socket = server.ask()
            socket.push(message)
            assertTrue(message.take(40), socket.cancelled)
            assertNotNull(server.state.turns.last().error)
        }
    }

    @Test fun reviewBelongsToOnePermissionEvenWhenIdAndEvidenceRepeat() = runTest {
        val server = PrivateServer(this)
        val socket = server.ask()
        socket.push(ASK)
        val old = server.state.permissions.single()
        socket.push(ASK)
        val ask = server.state.permissions.single()
        assertNotSame(old, ask)
        assertTrue(ask.readable)
        assertEquals("file:\n\t[\"a\"]", ask.detail)
        server.chat.decide(old, allow = true, reviewed = true)
        server.chat.decide(old, allow = false, reviewed = true)
        server.chat.decide(ask, allow = true, reviewed = false)
        assertEquals(1, socket.sent.size)
        server.chat.decide(ask, allow = true, reviewed = true)
        server.chat.decide(ask, allow = true, reviewed = true)
        assertTrue(server.state.permissions.isEmpty())
        assertEquals(2, socket.sent.size)
        val decision = socket.sent.last()
        assertEquals("permission", decision.getString("type"))
        assertEquals("1", decision.getString("id"))
        assertTrue(decision.getBoolean("allow"))
        socket.push(DONE)
    }

    @Test fun unsafeOrBlankEvidenceCanOnlyBeDenied() = runTest {
        val server = PrivateServer(this)
        val socket = server.ask()
        for (bad in listOf(ASK.replace("read", "re\\u202ead"), ASK.replace("file", "\\u0000"),
            JSONObject(ASK).put("detail", " \n\t\u2800").toString())) {
            socket.push(bad)
            val ask = server.state.permissions.single()
            assertFalse(ask.readable)
            server.chat.decide(ask, allow = true, reviewed = true)
            assertEquals(ask, server.state.permissions.single())
            server.chat.decide(ask, allow = false, reviewed = false)
            assertFalse(socket.sent.last().getBoolean("allow"))
            assertTrue(server.state.permissions.isEmpty())
        }
        socket.push(DONE)
    }

    @Test fun interruptionKeepsDraftButDiscardsAuthorityAndNeverReplays() = runTest {
        val server = PrivateServer(this)
        val old = server.ask()
        old.push(ASK)
        val ask = server.state.permissions.single()
        server.chat.draft("next")
        server.chat.send()
        server.chat.interrupt()
        assertTrue(old.cancelled)
        assertEquals("next", server.state.draft)
        assertTrue(server.state.permissions.isEmpty())
        assertNotNull(server.state.turns.single().error)
        val current = server.ask("next")
        assertEquals(0, current.sent.single().getJSONArray("history").length())
        current.push(ASK)
        server.chat.decide(ask, allow = true, reviewed = true)
        old.push(DONE)
        old.listener.onFailure(old, IOException("sensitive"), null)
        assertTrue(server.state.running)
        assertEquals(1, current.sent.size)
        current.listener.onFailure(current, IOException("sensitive"), null)
        testScheduler.runCurrent()
        assertFalse(server.state.running)
        assertFalse(server.state.turns.last().error!!.contains("sensitive"))
        assertEquals(2, server.sockets.size)
    }

    @Test fun stopCancelsTicketAndClearRejectsLateOpen() = runTest {
        val server = PrivateServer(this)
        var cancelled = false
        server.ticket = { try { awaitCancellation() } finally { cancelled = true } }
        server.submit()
        server.chat.stop()
        testScheduler.runCurrent()
        assertTrue(cancelled)
        assertTrue(server.sockets.isEmpty())
        server.ticket = { """{"ticket":"once"}""" }
        server.submit()
        val late = server.sockets.single()
        server.chat.draft("discard")
        server.chat.clear()
        late.open()
        late.push(ASK)
        server.submit("stale")
        assertEquals(1, server.sockets.size)
        assertTrue(late.sent.isEmpty())
        assertTrue(late.cancelled)
        assertEquals(PrivateState(controls = server.state.controls), server.state)
    }

    @Test fun failedDecisionInterruptsWithoutRetry() = runTest {
        val server = PrivateServer(this)
        val socket = server.ask()
        socket.push(ASK)
        socket.writable = false
        server.chat.decide(server.state.permissions.single(), allow = true, reviewed = true)
        testScheduler.runCurrent()
        assertTrue(socket.cancelled)
        assertTrue(server.state.permissions.isEmpty())
        assertNotNull(server.state.turns.single().error)
        assertEquals(1, server.sockets.size)
    }

    @Test fun scopeCancellationAbortsTheSocket() = runTest {
        val server = PrivateServer(this)
        val socket = server.ask()
        socket.push(ASK)
        backgroundScope.cancel()
        testScheduler.runCurrent()
        assertTrue(socket.cancelled)
        assertFalse(server.state.running)
        assertTrue(server.state.permissions.isEmpty())
    }

    @Test fun refusesBadTicketHandshakeAndMalformedUpdates() = runTest {
        val server = PrivateServer(this)
        server.ticket = { """{"ticket":"one, two"}""" }
        server.submit()
        assertTrue(server.sockets.isEmpty())
        server.ticket = { """{"ticket":"once"}""" }
        server.submit()
        val wrong = server.sockets.single()
        wrong.open("caudra.acp")
        assertTrue(wrong.cancelled)
        assertTrue(wrong.sent.isEmpty())
        for (message in listOf(
            """{"type":"unknown"}""", """{"type":"done","answer":123}""", """{"type":"done","answer":" "}""",
            """{"type":"usage","input":1,"output":2}""", """{"type":"usage","input":"1","output":2,"cost":null}""",
            """{"type":"tool","name":"read","extra":true}""", """{"type":"text","text":"first","text":"next"}""",
            """{"type":"text","text":"bad\ud800"}""", """{"type":"permission","id":1,"tool":"read","detail":"file"}""",
            "[".repeat(32_768), DONE + DONE,
        )) {
            val socket = server.ask()
            socket.push(message)
            assertTrue(socket.cancelled)
            assertNotNull(server.state.turns.last().error)
        }
        val binary = server.ask()
        binary.listener.onMessage(binary, ByteString.EMPTY)
        assertTrue(binary.cancelled)
    }

    @Test fun oversizedUtf8QuestionAndHistoryStayInTheDraft() = runTest {
        val server = PrivateServer(this)
        val oversized = "é".repeat(32_769)
        server.submit(oversized)
        assertEquals(oversized, server.state.draft)
        assertNotNull(server.state.error)
        assertTrue(server.requests.isEmpty())
        server.ask().push(JSONObject(DONE).put("answer", "x".repeat(1024 * 1024 - 64)).toString())
        assertNull(server.state.turns.single().error)
        server.submit("next")
        assertEquals("next", server.state.draft)
        assertNotNull(server.state.error)
        assertEquals(1, server.sockets.size)
    }
}
