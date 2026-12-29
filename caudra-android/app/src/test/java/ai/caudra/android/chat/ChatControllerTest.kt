package ai.caudra.android.chat

import ai.caudra.android.workspace.Fresh
import ai.caudra.android.workspace.Handoff
import ai.caudra.android.workspace.Launch
import ai.caudra.android.workspace.Place
import ai.caudra.android.workspace.QueueItem
import java.io.IOException
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import okhttp3.Request
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

private const val SESSION = "s1"
private const val CREATED = "s2"
private const val PROJECT_ROOT = "/work/app"
private const val REFUSED = "Refused"
private const val REPO = """[{"id":"p","root":"/project","name":"app","worktrees":[{"id":"w","root":"/project","branch":"main"}]}]"""
private const val LINKED = "node_0123456789abcdefghjkmnpqrs"

private class FakeServer : ChatLink {
    val requests = mutableListOf<String>()
    val sent = mutableListOf<JSONObject>()
    val sockets = mutableListOf<String>()
    var protocols: List<String> = emptyList()
    var replay: List<JSONObject> = emptyList()
    var holdLoad = false
    var refuseNew = false
    var sessionHeld = false
    var holders = "[]"
    var retry = false
    var childSessions = false
    var prompts = JSONObject()
    var settings = JSONObject("""{"configOptions":[{"id":"permissions","type":"select","currentValue":"ask","options":[]}]}""")
    var creation = JSONObject().put("sessionId", CREATED)
    var catalog: JSONObject? = null
    var open = false
    var projects = """[{"id":"p","root":"$PROJECT_ROOT","name":"app"}]"""
    var nodes = "[]"
    val creations = mutableListOf<Pair<String, JSONObject>>()
    var createdTree = ""
    val followed = mutableListOf<String>()
    var holdFollow = false
    override suspend fun beforePrompt(node: String, session: String) {
        followed += session
        if (holdFollow) awaitCancellation()
    }
    override suspend fun fresh(path: String, body: JSONObject): String {
        creations.add(path to body)
        return createdTree
    }
    private lateinit var listener: WebSocketListener

    val socket = object : WebSocket {
        override fun request(): Request = Request.Builder().url("http://localhost/").build()
        override fun queueSize(): Long = 0
        override fun send(text: String): Boolean {
            if (!open) return false
            val frame = JSONObject(text)
            sent += frame
            reply(frame)
            return true
        }
        override fun send(bytes: ByteString): Boolean = false
        override fun close(code: Int, reason: String?): Boolean {
            open = false
            return true
        }
        override fun cancel() {
            open = false
        }
    }

    override suspend fun request(method: String, path: String, body: JSONObject?): String {
        requests += "$method $path"
        return when {
            path == TICKET_PATH -> """{"ticket":"t${requests.size}"}"""
            path.endsWith("/projects") -> projects
            path == "/api/nodes" -> nodes
            path.endsWith("/sessions/held") -> holders
            path.contains("/sessions/") -> """{"cwd":"$PROJECT_ROOT"}"""
            else -> throw IOException(path)
        }
    }

    override suspend fun socket(path: String, protocols: List<String>, listener: WebSocketListener): WebSocket {
        sockets += path
        this.protocols = protocols
        this.listener = listener
        open = true
        return socket
    }

    private fun reply(frame: JSONObject) {
        when (frame.optString("method")) {
            INITIALIZE -> {
                val caps = if (retry) JSONObject("""{"_meta":{"caudra":{"features":["promptRetry"]}}}""") else JSONObject()
                if (childSessions) caps.put("_meta", JSONObject("""{"caudra":{"childWork":true,"childSessions":true}}"""))
                if (catalog != null) caps.put("_meta", JSONObject().put("caudra", JSONObject().put("features", JSONArray().put(START_MODEL_FEATURE))))
                answer(frame, JSONObject().put("agentCapabilities", caps.put("promptCapabilities", prompts))
                    .put("_meta", JSONObject().put("caudra", catalog ?: JSONObject())))
            }
            SESSION_LOAD -> if (sessionHeld) {
                push(JSONObject().put("id", frame.get("id")).put("error", JSONObject().put("code", -32001).put("message", REFUSED)))
            } else {
                replay.forEach { push(update(it)) }
                if (!holdLoad) answer(frame, settings)
            }
            SESSION_NEW -> if (refuseNew) {
                push(JSONObject().put("id", frame.get("id")).put("error", JSONObject().put("code", -32000).put("message", REFUSED)))
            } else {
                answer(frame, creation)
            }
        }
    }

    fun push(frame: JSONObject) = listener.onMessage(socket, frame.toString())

    fun answer(request: JSONObject, result: JSONObject = JSONObject()) =
        push(JSONObject().put("jsonrpc", "2.0").put("id", request.get("id")).put("result", result))

    fun update(update: JSONObject, session: String = SESSION) =
        JSONObject().put("method", SESSION_UPDATE).put("params", JSONObject().put("sessionId", session).put("update", update))

    fun fail() = listener.onFailure(socket, IOException("Canceled"), null)

    fun sentFor(method: String) = sent.filter { it.optString("method") == method }

    fun answers() = sent.filter { it.has("result") }
}

class ChatControllerTest {
    @get:Rule val folder = TemporaryFolder()
    private val server = FakeServer()
    private var ids = 0

    private fun TestScope.controller(opening: Opening? = Opening(SESSION, SELF_NODE, "Title"), launch: Launch? = null, choices: StartChoices = memoryChoices(), chats: RecentChats? = null): ChatController {
        val dispatcher = StandardTestDispatcher(testScheduler)
        return ChatController(server, opening, Outbox(folder.root, "server", dispatcher), dispatcher, worker = dispatcher,
            target = launch?.shown?.item?.place?.key, initialFresh = if (launch?.fresh == true) Fresh() else null, handoff = launch, choices = choices, chats = chats) { "id${ids++}" }
    }

    private fun ChatController.texts() = state.value.entries.map { (it as Message).text }

    @Test fun replayKeepsChildMessagesAndRequestsSeparateFromTheParent() = runTest {
        server.childSessions = true
        server.holdLoad = true
        val chat = controller()
        chat.start()
        runCurrent()
        val capabilities = server.sentFor(INITIALIZE).single().getJSONObject("params").getJSONObject("clientCapabilities").getJSONObject("_meta")
        assertTrue(capabilities.getBoolean("caudra/childSessions"))
        assertTrue(capabilities.getBoolean("caudra/childWork"))
        val child = "$SESSION/tsk_reader"
        val spawn = JSONObject().put("sessionId", SESSION).put("subagentId", "tsk_reader").put("childSessionId", child)
            .put("parentSessionId", SESSION).put("parentToolCallId", "delegate").put("description", "Find callers").put("startedAt", 1000)
        server.push(JSONObject().put("method", SUBAGENT_SPAWNED).put("params", spawn))
        val chunk = JSONObject("""{"sessionUpdate":"agent_message_chunk","messageId":"m","content":{"type":"text","text":"Child only"}}""")
        server.push(server.update(chunk, child))
        server.push(server.update(chunk.put("content", JSONObject().put("type", "text").put("text", "Parent only"))))
        fun ask(session: String, id: Int) {
            val params = permissionParams(shellCall()).put("sessionId", session).put("subagentId", "tsk_reader")
            server.push(JSONObject().put("id", id).put("method", REQUEST_PERMISSION).put("params", params))
        }
        ask("other/tsk_reader", 5)
        ask("$SESSION/unannounced", 6)
        ask(child, 7)
        runCurrent()
        val permission = chat.state.value.asks.single() as PermissionAsk
        assertFalse(chat.dismiss(permission))
        server.answer(server.sentFor(SESSION_LOAD).single(), server.settings)
        runCurrent()
        assertEquals(listOf("Parent only"), chat.texts())
        assertEquals("Child only", (chat.children.state.value.single().entries.single() as Message).text)
        assertFalse(chat.select(permission, permission.allowOnce!!, reviewed = false))
        assertTrue(chat.dismiss(permission))
        assertEquals(7, server.answers().single().getInt("id"))
        ask(child, 8)
        runCurrent()
        val stale = chat.state.value.asks.single()
        chat.pause()
        assertFalse(chat.dismiss(stale))
        chat.close()
    }

    @Test fun aFailedTurnIsARowOfTheConversationAndARefusedPromptIsNot() = runTest {
        val chat = controller()
        chat.start()
        runCurrent()
        server.push(JSONObject("""{"method":"$TURN_STARTED","params":{"sessionId":"$SESSION","promptId":"elsewhere"}}"""))
        server.push(JSONObject("""{"method":"$TURN_ENDED","params":{"sessionId":"$SESSION","promptId":"elsewhere","error":{"message":"Overloaded"}}}"""))
        server.push(JSONObject("""{"method":"$SESSION_DELIVERY","params":{"sessionId":"$SESSION","kind":"retrying","message":"Saving again"}}"""))
        runCurrent()
        assertEquals(listOf("Overloaded", "Saving again"), chat.state.value.entries.map { (it as Notices).text })
        assertNull(chat.state.value.notice)
        assertTrue(chat.send("hello"))
        advanceUntilIdle()
        server.push(JSONObject().put("id", server.sentFor(SESSION_PROMPT).single().get("id")).put("error", JSONObject().put("code", -32000).put("message", REFUSED)))
        advanceUntilIdle()
        assertEquals(REFUSED, chat.state.value.notice)
        assertEquals(2, chat.state.value.entries.size)
        chat.close()
    }

    @Test fun aTurnALimitEndedKeepsItsPromptAndOffersWhatASpaceBlocks() = runTest {
        val chat = controller()
        chat.start()
        runCurrent()
        val by = """{"space":{"id":"spc_a","name":"Release"}}"""
        fun error(refusal: String) = JSONObject("""{"code":-32603,"message":"$REFUSED","data":{"details":"$REFUSED","kind":"limitRefused","refusal":$refusal}}""")
        val blocked = error("""{"refusal":"blocked","part":{"model":"chat"},"item":"openai/gpt-5","by":$by}""")
        for ((text, error) in listOf("first" to blocked, "second" to error("""{"refusal":"paused","by":$by}"""))) {
            assertTrue(chat.send(text))
            advanceUntilIdle()
            server.push(JSONObject().put("id", server.sentFor(SESSION_PROMPT).last().get("id")).put("error", error))
            advanceUntilIdle()
        }
        told(TURN_ENDED, JSONObject().put("promptId", "elsewhere").put("error", blocked).toString())
        runCurrent()
        val rows = chat.state.value.entries
        assertEquals(listOf("first", "second"), rows.filterIsInstance<Message>().map { it.text })
        val told = rows.filterIsInstance<Notices>().map { it.items.single() }
        assertEquals(listOf(REFUSED, REFUSED, REFUSED), told.map { it.text })
        assertEquals(listOf("openai/gpt-5", null, "openai/gpt-5"), told.map { it.refusal?.item })
        assertEquals(emptyList<PendingPrompt>(), chat.state.value.pending)
        assertNull(chat.state.value.notice)
        chat.close()
    }

    private fun TestScope.changeable(pending: Boolean = false): ChatController {
        val features = listOf(FORK_FEATURE, REWIND_FEATURE, RETRY_FEATURE, REVERT_FEATURE, REVERT_AT_FEATURE, UNREVERT_FEATURE, "queue")
        server.settings.put("_meta", JSONObject().put("caudra", JSONObject().put("features", JSONArray(features)).put("pendingRevert", pending)))
        server.replay = listOf("user" to "First", "agent" to "Reply", "user" to "Second", "agent" to "Failed").mapIndexed { index, (role, text) ->
            JSONObject().put("sessionUpdate", "${role}_message_chunk").put("messageId", messages[index]).put("content", JSONObject().put("type", "text").put("text", text))
        }
        return controller().also { it.start(); runCurrent() }
    }

    private val messages = List(4) { MessageIds.next() }

    private fun told(method: String, params: String) = server.push(JSONObject().put("method", method).put("params", JSONObject(params).put("sessionId", SESSION)))

    private fun params(method: String) = server.sentFor(method).single().getJSONObject("params")

    @Test fun editingAPromptTakesItOutAndHandsItBack() = runTest {
        val chat = changeable()
        val drafts = mutableListOf<Draft>()
        chat.editPrompt(chat.state.value.entries[2], Draft("Mine"), drafts::add)
        chat.editPrompt(chat.state.value.entries[0], Draft("Mine"), drafts::add)
        runCurrent()
        assertTrue(chat.state.value.sending)
        assertEquals(messages[2], params(SESSION_REWIND).getString("messageId"))
        told(SESSION_REWOUND, """{"messageId":"${messages[2]}"}""")
        server.answer(server.sentFor(SESSION_REWIND).single(), JSONObject("""{"prompt":[{"type":"text","text":"Second"}]}"""))
        runCurrent()
        assertEquals(listOf("First", "Reply"), chat.texts())
        assertEquals(listOf(Draft("Second"), Draft("Second")), drafts)
        assertFalse(chat.state.value.sending)
        assertEquals(1, server.sockets.size)
        told(SESSION_REWOUND, """{"messageId":"${MessageIds.next()}"}""")
        runCurrent()
        assertEquals(2, server.sockets.size)
        chat.close()
    }

    @Test fun anEditTheServerRefusesReturnsTheDraftAndOneItNeverAnswersKeepsThePrompt() = runTest {
        val chat = changeable()
        var draft = Draft("Mine")
        fun edit() = chat.editPrompt(chat.state.value.entries[2], draft) { draft = it }
        edit()
        runCurrent()
        server.push(JSONObject().put("id", server.sentFor(SESSION_REWIND).single().get("id")).put("error", JSONObject().put("code", -32000).put("message", REFUSED)))
        runCurrent()
        assertEquals(Draft("Mine"), draft)
        assertEquals(REFUSED, chat.state.value.notice)
        edit()
        runCurrent()
        chat.pause()
        runCurrent()
        assertEquals(Draft("Second"), draft)
        chat.close()
    }

    @Test fun howATurnEndedOutlivesAReconnectUntilTheConversationMovesOn() = runTest {
        val chat = changeable()
        told(TURN_ENDED, """{"promptId":"p","error":"Overloaded"}""")
        runCurrent()
        fun notices() = chat.state.value.entries.filterIsInstance<Notices>().map { it.text }
        repeat(2) {
            chat.pause()
            chat.resume()
            runCurrent()
            assertEquals(listOf("Overloaded"), notices())
        }
        chat.pause()
        server.replay = server.replay.dropLast(2)
        chat.resume()
        runCurrent()
        assertTrue(notices().isEmpty())
        chat.close()
    }

    @Test fun aChatOpensWithHowItEndedAndKeepsThatUntilTheHubAnswers() = runTest {
        val chats = RecentChats(MemoryRows(), { true }, StandardTestDispatcher(testScheduler))
        fun reply(id: String, text: String) = JSONObject("""{"sessionUpdate":"$AGENT_CHUNK","messageId":"$id","content":{"type":"text","text":"$text"}}""")
        server.replay = listOf(reply("a", "First"))
        controller(chats = chats).run {
            assertTrue(state.value.entries.isEmpty())
            start()
            runCurrent()
            close()
        }
        server.replay = listOf(reply("a", "First"), reply("b", "Second"))
        server.holdLoad = true
        val again = controller(chats = chats)
        assertEquals(listOf("First"), again.texts())
        again.start()
        runCurrent()
        assertEquals(Phase.Connecting, again.state.value.phase)
        assertEquals(listOf("First"), again.texts())
        server.fail()
        runCurrent()
        assertTrue(again.state.value.phase is Phase.Offline)
        assertEquals(listOf("First"), again.texts())
        server.holdLoad = false
        again.reconnect()
        runCurrent()
        assertEquals(listOf("First", "Second"), again.texts())
        again.close()
        assertEquals(2, chats["$SELF_NODE/$SESSION"]?.size)
    }

    @Test fun aRevertReloadsOnceItIsAnsweredAndCanBeUndone() = runTest {
        val chat = changeable()
        val said = mutableListOf<String>()
        chat.revert(chat.state.value.entries[1], RestoreMode.Files, said::add)
        runCurrent()
        assertEquals("files", params(SESSION_REVERT).getString("mode"))
        assertEquals("agent", params(SESSION_REVERT).getJSONObject("at").getString("role"))
        told(SESSION_BOUNDARY, """{"sequence":1}""")
        runCurrent()
        assertEquals(1, server.sockets.size)
        server.answer(server.sentFor(SESSION_REVERT).single(), JSONObject("""{"status":"applied"}"""))
        runCurrent()
        assertEquals(listOf("Reverted."), said)
        assertEquals(2, server.sockets.size)
        assertEquals(Phase.Ready, chat.state.value.phase)
        told(REVERT_PENDING, """{"pending":true}""")
        runCurrent()
        chat.undoRevert(said::add)
        runCurrent()
        server.answer(server.sentFor(SESSION_UNREVERT).single(), JSONObject("""{"status":"unchanged"}"""))
        runCurrent()
        assertEquals("Nothing to revert.", chat.state.value.notice)
        told(SESSION_BOUNDARY, """{"sequence":2}""")
        runCurrent()
        assertEquals(3, server.sockets.size)
        assertFalse(chat.state.value.pendingRevert)
        chat.close()
    }

    @Test fun aForkOpensWithThePromptItStartsBefore() = runTest {
        val chat = changeable()
        told(TURN_STARTED, """{"promptId":"elsewhere"}""")
        runCurrent()
        val forks = mutableListOf<Fork>()
        chat.fork(chat.state.value.entries[2], forks::add)
        runCurrent()
        val params = params(SESSION_FORK)
        assertEquals(PROJECT_ROOT, params.getString("cwd"))
        assertEquals(messages[2], params.getJSONObject("at").getString("messageId"))
        server.answer(server.sentFor(SESSION_FORK).single(), JSONObject(
            """{"sessionId":"$CREATED","_meta":{"caudra":{"fork":{"draft":[{"type":"text","text":"Second"}],"warning":"Shared files","loadRequired":true}}}}"""))
        runCurrent()
        val fork = forks.single()
        assertEquals(listOf(CREATED, Draft("Second"), "Shared files"), listOf(fork.id, fork.draft, fork.warning))
        assertTrue(chat.state.value.running)
        chat.fork(chat.state.value.entries[0], forks::add)
        runCurrent()
        server.push(JSONObject().put("id", server.sentFor(SESSION_FORK).last().get("id")).put("error", JSONObject().put("code", -32000).put("message", REFUSED)))
        runCurrent()
        assertEquals(1, forks.size)
        assertEquals(REFUSED, chat.state.value.notice)
        chat.close()
    }

    @Test fun aFinishedPlanIsImplementedHereOrInAFreshSession() = runTest {
        val chat = changeable()
        val done = mutableListOf<Fork?>()
        chat.implementPlan(false, done::add)
        chat.implementPlan(true, done::add)
        runCurrent()
        assertFalse(params(IMPLEMENT_PLAN).getBoolean("clearContext"))
        server.push(JSONObject().put("id", server.sentFor(IMPLEMENT_PLAN).single().get("id")).put("error", JSONObject().put("code", -32000).put("message", REFUSED)))
        runCurrent()
        assertEquals(REFUSED, chat.state.value.notice)
        assertTrue(done.isEmpty())
        chat.implementPlan(false, done::add)
        runCurrent()
        server.answer(server.sentFor(IMPLEMENT_PLAN).last(), JSONObject())
        runCurrent()
        assertEquals(listOf(null), done)
        chat.implementPlan(true, done::add)
        runCurrent()
        assertTrue(server.sentFor(IMPLEMENT_PLAN).last().getJSONObject("params").getBoolean("clearContext"))
        server.answer(server.sentFor(IMPLEMENT_PLAN).last(), JSONObject("""{"sessionId":"$CREATED","warning":"The plan was cut"}"""))
        runCurrent()
        val fresh = done.last()!!
        assertEquals(listOf(CREATED, "New session", null, "The plan was cut"), listOf(fresh.id, fresh.title, fresh.draft, fresh.warning))
        assertNull(chat.state.value.notice)
        assertEquals(listOf(SESSION, SESSION, CREATED), server.followed)
        chat.close()
    }

    @Test fun aPlanWaitsForThePromptThatChangesIt() = runTest {
        val chat = changeable()
        val offered = chat.state.value.planTurn
        server.holdFollow = true
        assertTrue(chat.send("Change step 2"))
        runCurrent()
        assertFalse(chat.state.value.canImplementPlan)
        chat.implementPlan(false) {}
        advanceUntilIdle()
        assertEquals(1, server.sentFor(SESSION_PROMPT).size)
        assertTrue(server.sentFor(IMPLEMENT_PLAN).isEmpty())
        assertNotEquals(offered, chat.state.value.planTurn)
        chat.close()
    }

    @Test fun anImplementationTheConnectionLosesIsToldAsUnknown() = runTest {
        val chat = changeable()
        val offered = chat.state.value.planTurn
        chat.implementPlan(true) { throw AssertionError() }
        runCurrent()
        chat.pause()
        runCurrent()
        assertTrue(chat.state.value.notice!!.contains("session list"))
        chat.resume()
        runCurrent()
        assertTrue(chat.state.value.notice!!.contains("session list"))
        assertTrue(chat.state.value.canImplementPlan)
        assertEquals(offered, chat.state.value.planTurn)
        chat.close()
    }

    @Test fun aRetriedPromptRunsAgainAndItsFailureIsToldOnce() = runTest {
        val chat = changeable()
        fun refuse() = server.push(JSONObject().put("id", server.sentFor(SESSION_RETRY).last().get("id")).put("error", JSONObject().put("code", -32000).put("message", REFUSED)))
        chat.retryPrompt(chat.state.value.entries[0])
        chat.retryPrompt(chat.state.value.entries[2])
        runCurrent()
        assertTrue(chat.state.value.sending)
        told(TURN_STARTED, """{"promptId":"again"}""")
        told(SESSION_REWOUND, """{"messageId":"${messages[2]}"}""")
        runCurrent()
        assertFalse(chat.state.value.sending)
        assertTrue(chat.state.value.running)
        assertEquals(listOf("First", "Reply"), chat.texts())
        told(TURN_ENDED, """{"promptId":"again","error":{"message":"$REFUSED"}}""")
        refuse()
        runCurrent()
        assertNull(chat.state.value.notice)
        assertEquals(REFUSED, (chat.state.value.entries.last() as Notices).text)
        chat.retryPrompt(chat.state.value.entries[0])
        runCurrent()
        refuse()
        runCurrent()
        assertEquals(REFUSED, chat.state.value.notice)
        assertFalse(chat.state.value.sending)
        chat.close()
    }

    private fun sideNotice(method: String, run: Int, body: JSONObject, session: String = SESSION) {
        val params = body.put("sessionId", session).put("asideId", run.toString()).put("runId", run).put("threadId", 1)
        server.push(JSONObject().put("method", method).put("params", params))
    }

    private fun TestScope.formChat(): ChatController {
        server.settings.put("_meta", JSONObject("""{"caudra":{"features":["btw","btw/clarify","btw/suggest","btw/tasks","btw/summarize"]}}"""))
        return controller().also { it.start(); runCurrent() }
    }

    private fun TestScope.question(chat: ChatController, fields: String, source: Boolean = false): QuestionAsk {
        val question = JSONObject().put("request_id", "q").put("questions", JSONArray(fields))
        if (source) question.put("source", JSONObject("""{"message":"Form","server":"Calendar"}"""))
        val params = JSONObject().put("sessionId", SESSION).put("question", question).put("subagentId", "task")
        server.push(JSONObject().put("id", 7).put("method", NATIVE_QUESTION).put("params", params))
        runCurrent()
        return chat.state.value.asks.single() as QuestionAsk
    }

    private fun TestScope.finishSide(run: Int, suggestion: String? = null): JSONObject {
        val request = server.sentFor(BTW_ASK).last()
        val result = JSONObject("""{"clarifying":true,"outcome":"answered","answer":"Explanation"}""")
        if (suggestion != null) result.put("suggestion", JSONObject().put("answers", JSONArray(suggestion)))
        sideNotice(BTW_ENDED, run, result)
        server.answer(request, JSONObject().put("asideId", run.toString()).put("runId", run))
        runCurrent()
        return request.getJSONObject("params")
    }

    @Test fun clarifySendsOnlyDisplayedQuestionsAndAppliesSuggestionsToEditableDrafts() = runTest {
        val chat = formChat()
        val ask = question(chat, """[
            {"header":"Region","question":"Which region?","options":[{"label":"eu","description":"Europe"},{"label":"us"}]},
            {"question":"Flags?","multiple":true,"options":[{"label":"A"},{"label":"B"}]},
            {"question":"Name?","answer":{"kind":"text"},"default":["private default"]},
            {"question":"Count?","answer":{"kind":"number","integer":true,"maximum":3}}
        ]""")
        val form = chat.formFor(ask)!!
        chat.side.draft = "unrelated side draft"
        chat.side.show(form)
        val drafts = listOf(QuestionDraft(listOf("us"), ""), QuestionDraft(listOf("A"), "private draft"),
            ask.questions[2].initialDraft(), QuestionDraft(emptyList(), "1"))
        assertTrue(chat.askSide(SideQuestion("What is best?", form = form)))
        val clarify = finishSide(1)
        assertEquals("task", clarify.getString("taskId"))
        assertFalse(clarify.getJSONObject("clarify").has("questions"))
        val context = clarify.getJSONObject("clarify").getString("context")
        assertTrue(context.startsWith("About: 1/4 · Region\nWhich region?\n(single answer)\n- eu\n  Europe\n- us"))
        assertFalse(context.contains("private"))
        assertFalse(context.contains("draft"))
        assertFalse(chat.side.canSummarize)
        assertTrue(chat.askSide(SideQuestion("", SideAction.Suggest, form)))
        val params = finishSide(2, """[{"question":1,"pick":["eu"],"why":"The deploy\n already runs there."},{"question":2,"pick":["B","C"]},{"question":2,"pick":["C"],"why":"Nothing fits."},
            {"question":3,"custom":"Example","why":"Ships today."},{"question":4,"custom":"4","why":"Over the limit."},{"question":7,"custom":"extra"}]""")
        assertTrue(params.getBoolean("suggest"))
        assertEquals("", params.getString("question"))
        assertFalse(params.has("summarize") || params.has("newThread") || params.has("catchUp"))
        assertEquals(context, params.getJSONObject("clarify").getString("context"))
        val descriptors = params.getJSONObject("clarify").objects("questions")
        assertEquals(listOf("eu", "us"), descriptors.first().strings("labels"))
        assertTrue(descriptors[1].getBoolean("multiple"))
        assertTrue(descriptors[2].getBoolean("typed"))
        assertEquals("private default", drafts[2].typed)
        val applied = chat.applySuggestion(ask, drafts, "mine")!!
        assertEquals(listOf(QuestionDraft(listOf("eu"), ""), QuestionDraft(listOf("A", "B"), "private draft"),
            QuestionDraft(emptyList(), "Example"), drafts.last()), applied.drafts)
        assertEquals("mine\nRegion: The deploy already runs there.\nQ3: Ships today.", applied.note)
        assertNull(chat.applySuggestion(ask, drafts))
        assertEquals("unrelated side draft", chat.side.draft)
        assertFalse(chat.submit(ask, applied.drafts, reviewed = false))
        val reply = JSONObject(ask.reply(applied.drafts, applied.note)!!.getString("reply"))
        assertEquals(applied.note, reply.getString("note"))
        assertEquals("[[\"eu\"],[\"A\",\"B\",\"private draft\"],[\"Example\"],[\"1\"]]", reply.getJSONArray("answers").toString())
        assertTrue(server.answers().isEmpty())
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        assertEquals(ask, chat.state.value.asks.single())
        chat.close()
    }

    @Test fun aSuggestionNeedsNoQuestionBeforeIt() = runTest {
        val chat = formChat()
        val ask = question(chat, """[{"question":"Which?","options":[{"label":"eu"}]}]""")
        val form = chat.formFor(ask)!!
        assertTrue(chat.side.suggests(form))
        chat.side.show(form)
        assertTrue(chat.askSide(SideQuestion("", SideAction.Suggest, form)))
        assertFalse(chat.side.suggested(form))
        finishSide(1, """[{"question":1,"pick":["eu"]}]""")
        assertTrue(chat.side.suggested(form))
        assertEquals(listOf("eu"), chat.applySuggestion(ask, ask.questions.map { it.initialDraft() })!!.drafts.single().picked)
        assertFalse(chat.side.suggested(form))
        chat.close()
    }

    @Test fun repeatedQuestionIdCannotInheritPendingOrCompletedSuggestions() = runTest {
        val chat = formChat()
        val fields = """[{"question":"Which?","options":[{"label":"eu"}]}]"""
        val ask = question(chat, fields)
        val old = chat.formFor(ask)!!
        chat.side.show(old)
        assertTrue(chat.askSide(SideQuestion("Why?", form = old)))
        finishSide(1)
        assertTrue(chat.askSide(SideQuestion("", SideAction.Suggest, old)))
        val next = question(chat, fields)
        assertFalse(chat.side.open)
        val form = chat.formFor(next)!!
        chat.side.show(form)
        finishSide(2, """[{"question":1,"pick":["eu"]}]""")
        val drafts = ask.questions.map { it.initialDraft() }
        assertFalse(chat.side.suggested(form))
        assertTrue(chat.side.visible.isEmpty())
        assertNull(chat.applySuggestion(next, drafts))
        assertNull(chat.applySuggestion(ask, drafts))
        assertFalse(chat.askSide(SideQuestion("Stale", form = old)))
        server.push(JSONObject("""{"method":"$QUESTION_RESOLVED","params":{"requestId":"q"}}"""))
        runCurrent()
        assertFalse(chat.side.open)
        assertNull(chat.formFor(next))
        assertTrue(server.answers().isEmpty())
        chat.close()
    }

    @Test fun secretsAreNeverClarifiedAndServerFormsNeverOfferSuggestions() = runTest {
        val chat = formChat()
        val secret = question(chat, """[{"question":"Token?","answer":{"kind":"secret","name":"TOKEN"}}]""")
        assertNull(chat.formFor(secret))
        val mixed = question(chat, """[{"question":"Name?"},{"question":"Key?","answer":{"kind":"secret"}}]""")
        assertNull(chat.formFor(mixed))
        val ask = question(chat, """[{"question":"When?","answer":{"kind":"text"}}]""", source = true)
        assertFalse(ask.takesNote)
        assertEquals("[[\"today\"]]", ask.reply(listOf(QuestionDraft(emptyList(), "today")), "a note")!!.getString("reply"))
        val form = chat.formFor(ask)!!
        chat.side.show(form)
        assertTrue(chat.askSide(SideQuestion("What format?", form = form)))
        assertFalse(finishSide(1).has("taskId"))
        assertFalse(chat.side.canSuggest)
        assertFalse(chat.askSide(SideQuestion("", SideAction.Suggest, form)))
        assertTrue(chat.dismiss(ask))
        assertFalse(chat.side.open)
        assertNull(chat.formFor(ask))
        assertEquals(1, server.sentFor(BTW_ASK).size)
        chat.close()
    }

    @Test fun sideQuestionStreamsBesideMainTurnAndStopsOnlyItsOwnRun() = runTest {
        server.settings.put("_meta", JSONObject("""{"caudra":{"features":["btw","btw/shared"]}}"""))
        val chat = controller()
        chat.start()
        runCurrent()
        server.push(JSONObject("""{"method":"$TURN_STARTED","params":{"sessionId":"$SESSION","promptId":"main"}}"""))
        runCurrent()
        assertTrue(chat.state.value.running)
        assertTrue(chat.send("/btw"))
        assertTrue(chat.side.open)
        assertTrue(server.sentFor(BTW_ASK).isEmpty())
        chat.side.draft = "Follow-up"
        var clears = 0
        assertTrue(chat.send("/btw Why?") { clears++ })
        assertFalse(chat.send("/btw Another") { clears++ })
        val ask = server.sentFor(BTW_ASK).single()
        assertEquals(SESSION, ask.getJSONObject("params").getString("sessionId"))
        assertEquals("Why?", ask.getJSONObject("params").getString("question"))
        assertEquals(1, clears)
        sideNotice(BTW_STARTED, 9, JSONObject().put("question", "Wrong chat"), "other")
        sideNotice(BTW_STARTED, 7, JSONObject().put("question", "Why?"))
        sideNotice(BTW_UPDATE, 7, JSONObject().put("type", "text").put("text", "Side"))
        sideNotice(BTW_UPDATE, 7, JSONObject().put("type", "session").put("update", chunk("agent_message_chunk", "Side", "m1")))
        server.push(server.update(chunk("agent_message_chunk", "Main", "m1")))
        server.answer(ask, JSONObject("""{"asideId":"7","runId":7}"""))
        runCurrent()
        val exchange = chat.side.exchanges.single()
        assertNull(exchange.from)
        assertEquals("Why?", exchange.question)
        assertEquals("Side", (exchange.entries.single() as Message).text)
        assertEquals(listOf("Main"), chat.texts())
        chat.side.hide()
        assertTrue(chat.side.busy)
        assertTrue(server.sentFor(BTW_CANCEL).isEmpty())
        chat.stopSide()
        chat.stopSide()
        val cancel = server.sentFor(BTW_CANCEL).single()
        assertEquals(7, cancel.getJSONObject("params").getInt("runId"))
        assertEquals(SESSION, cancel.getJSONObject("params").getString("sessionId"))
        sideNotice(BTW_ENDED, 7, JSONObject().put("outcome", "cancelled"))
        server.answer(cancel, JSONObject().put("cancelled", true))
        runCurrent()
        assertTrue(chat.side.unread)
        assertFalse(chat.side.busy)
        assertEquals(SideOutcome.Cancelled, exchange.outcome)
        assertEquals("Follow-up", chat.side.draft)
        assertTrue(chat.state.value.running)
        assertTrue(chat.state.value.pending.isEmpty())
        assertTrue(server.sentFor(SESSION_CANCEL).isEmpty())
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        chat.close()
    }

    @Test fun sharedSideHistoryIncludesToolProgressAndOnlyUsesExplicitSummaryResults() = runTest {
        server.settings.put("_meta", JSONObject("""{"caudra":{"features":["btw","btw/summarize","btw/newThread","btw/catchUp"]}}"""))
        val chat = controller()
        chat.start()
        runCurrent()
        sideNotice(BTW_STARTED, 3, JSONObject("""{"question":"Which file?","controller":{"label":"Laptop"}}"""))
        sideNotice(BTW_UPDATE, 3, JSONObject("""{"type":"session","update":{"sessionUpdate":"tool_call","toolCallId":"t","status":"in_progress"}}"""))
        sideNotice(BTW_UPDATE, 3, JSONObject("""{"type":"event","notification":{"event":{"type":"shellOutput","toolCallId":"t","tail":"Found"}}}"""))
        sideNotice(BTW_ENDED, 3, JSONObject("""{"outcome":"answered","answer":"Here"}"""))
        runCurrent()
        val first = chat.side.exchanges.single()
        assertFalse(chat.side.open)
        assertEquals("Laptop", first.from)
        assertEquals("Found", (first.entries.first() as ToolCall).output)
        assertEquals("Here", (first.entries.last() as Message).text)
        assertNull(first.result)
        assertTrue(chat.askSide(SideQuestion("", SideAction.Summarize)))
        val summary = server.sentFor(BTW_ASK).single()
        val params = summary.getJSONObject("params")
        assertFalse(params.has("newThread"))
        assertEquals("chat", params.getJSONObject("summarize").getString("target"))
        sideNotice(BTW_ENDED, 4, JSONObject("""{"outcome":"answered","answer":"The file"}"""))
        server.answer(summary, JSONObject("""{"asideId":"4","runId":4}"""))
        runCurrent()
        assertEquals(2, chat.side.exchanges.size)
        assertEquals("The file", chat.side.exchanges.last().result)
        assertTrue(chat.state.value.entries.isEmpty())
        chat.side.reset()
        assertTrue(chat.send("/catchup the files"))
        val catchUp = server.sentFor(BTW_ASK).last().getJSONObject("params")
        assertTrue(catchUp.getBoolean("newThread"))
        assertEquals("", catchUp.getString("question"))
        assertEquals("the files", catchUp.getJSONObject("catchUp").getString("focus"))
        assertTrue(chat.side.exchanges.isEmpty())
        chat.close()
    }

    @Test fun unsupportedOrDisconnectedSideQuestionsNeverBecomePromptsOrOutboxMessages() = runTest {
        val chat = controller()
        chat.start()
        runCurrent()
        assertFalse(chat.send("/btw Secrets") { error("Lost draft") })
        assertEquals(SIDE_UNSUPPORTED, chat.state.value.notice)
        assertFalse(chat.side.open)
        chat.enqueue("/catchup") { error("Lost draft") }
        server.fail()
        runCurrent()
        assertFalse(chat.send("/btw offline") { error("Lost draft") })
        runCurrent()
        assertTrue(chat.state.value.pending.isEmpty())
        assertTrue(server.sentFor(BTW_ASK).isEmpty())
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        chat.close()
    }

    @Test fun sideRefusalAndDisconnectPreserveDraftWithoutResendingOnReconnect() = runTest {
        server.creation.put("_meta", JSONObject("""{"caudra":{"features":["btw"]}}"""))
        val chat = controller(null)
        chat.start()
        runCurrent()
        chat.create()
        runCurrent()
        assertTrue(chat.send("/btw First"))
        val request = server.sentFor(BTW_ASK).single()
        assertEquals(CREATED, request.getJSONObject("params").getString("sessionId"))
        server.push(JSONObject().put("id", request.get("id")).put("error", JSONObject().put("code", -32600).put("message", REFUSED)))
        runCurrent()
        assertEquals(REFUSED, chat.side.error)
        assertEquals("First", chat.side.draft)
        assertNull(chat.state.value.notice)
        assertTrue(chat.askSide(SideQuestion("Next")))
        server.answer(server.sentFor(BTW_ASK).last(), JSONObject("""{"asideId":"9","runId":9}"""))
        sideNotice(BTW_UPDATE, 9, JSONObject("""{"type":"text","text":"Partial"}"""), CREATED)
        runCurrent()
        chat.pause()
        chat.resume()
        runCurrent()
        val last = chat.side.exchanges.single()
        assertEquals(SideOutcome.Interrupted, last.outcome)
        assertEquals("Partial", (last.entries.single() as Message).text)
        assertFalse(chat.side.supported)
        assertFalse(chat.side.busy)
        assertEquals(2, server.sentFor(BTW_ASK).size)
        sideNotice(BTW_STARTED, 9, JSONObject().put("question", "After restart"), CREATED)
        sideNotice(BTW_ENDED, 9, JSONObject("""{"outcome":"answered","answer":"Fresh"}"""), CREATED)
        runCurrent()
        assertEquals(2, chat.side.exchanges.size)
        assertEquals(SideOutcome.Interrupted, last.outcome)
        assertEquals("Fresh", (chat.side.exchanges.last().entries.single() as Message).text)
        chat.close()
    }

    private fun listing(revision: Int, message: String? = null): JSONObject {
        val items = JSONArray()
        if (message != null) items.put(JSONObject("""{"id":9,"messageId":"$message","summary":"summary only","lane":"queue","editing":false,
            "attachments":{"images":0,"documents":0,"commits":0,"mentions":0}}"""))
        return JSONObject().put("revision", revision).put("delivery", "separate").put("items", items)
    }

    private fun TestScope.liveQueue(): ChatController {
        server.settings.put("_meta", JSONObject("""{"caudra":{"features":["queue/lanes","queue/messageId","queue/content"]}}"""))
        val chat = controller()
        chat.start()
        runCurrent()
        server.answer(server.sentFor("${QUEUE_PREFIX}list").single(), listing(1))
        server.push(JSONObject("""{"method":"$TURN_STARTED","params":{"sessionId":"$SESSION","promptId":"first"}}"""))
        runCurrent()
        return chat
    }

    private fun announce(queue: JSONObject, session: String = SESSION) = server.push(
        JSONObject().put("method", QUEUE_CHANGED).put("params", queue.put("sessionId", session)),
    )

    @Test fun queuedPromptClearsOnlyOnItsOwnAdmissionAndNeverReplaysFromTheOutbox() = runTest {
        val chat = liveQueue()
        var clears = 0
        chat.enqueue("Next") { clears++ }
        chat.enqueue("Duplicate") { clears++ }
        val sent = server.sentFor(SESSION_PROMPT).single()
        val meta = sent.getJSONObject("params").getJSONObject("_meta")
        val message = meta.getJSONObject("caudra").getString("messageId")
        assertEquals("queue", meta.getJSONObject("caudra").getString("delivery"))
        announce(listing(9, message), "other")
        announce(listing(2, "someone-else"))
        runCurrent()
        assertEquals(0, clears)
        assertTrue(chat.state.value.sending)
        announce(listing(3, message))
        announce(listing(2))
        runCurrent()
        assertEquals(1, clears)
        assertTrue(chat.state.value.pending.isEmpty())
        assertEquals(message, chat.state.value.owner?.waiting?.single()?.messageId)
        assertTrue(chat.state.value.entries.isEmpty())
        server.answer(sent, JSONObject().put("stopReason", "cancelled"))
        advanceUntilIdle()
        assertTrue(chat.state.value.running)
        assertEquals(1, clears)
        chat.close()
    }

    @Test fun unconfirmedLivePromptKeepsDraftAndLateAckDoesNotClearNewEdits() = runTest {
        val chat = liveQueue()
        var clears = 0
        chat.enqueue("Later") { clears++ }
        advanceUntilIdle()
        assertEquals(QUEUE_UNKNOWN, chat.state.value.notice)
        assertFalse(chat.state.value.sending)
        server.answer(server.sentFor(SESSION_PROMPT).single())
        runCurrent()
        assertEquals(0, clears)
        chat.enqueue("Disconnected") { clears++ }
        server.fail()
        runCurrent()
        assertNull(chat.state.value.owner)
        assertFalse(chat.state.value.sending)
        assertEquals(0, clears)
        assertTrue(chat.state.value.pending.isEmpty())
        chat.close()
    }

    @Test fun queueEditorReadsFullPromptAndCannotOverwriteNewerRevision() = runTest {
        val chat = liveQueue()
        announce(listing(2, "m"))
        runCurrent()
        val queue = requireNotNull(chat.state.value.owner)
        val item = queue.waiting.single()
        val text = async { chat.queuedText(queue, item) }
        runCurrent()
        server.answer(server.sentFor("${QUEUE_PREFIX}get").single(), JSONObject("""{"prompt":[{"type":"text","text":"whole prompt"}]}"""))
        assertEquals("whole prompt", text.await())
        val save = async { chat.changeQueue(queue, item, QueueAction.Edit, "Edited") }
        runCurrent()
        val sent = server.sentFor("${QUEUE_PREFIX}edit").single()
        val params = sent.getJSONObject("params")
        assertEquals(2, params.getInt("expectedRevision"))
        assertEquals(9, params.getInt("id"))
        assertEquals("Edited", params.getJSONArray("prompt").getJSONObject(0).getString("text"))
        announce(listing(4))
        server.answer(sent, JSONObject().put("outcome", JSONObject().put("status", "stale")).put("queue", listing(3, "m")))
        assertEquals(QUEUE_STALE, save.await())
        assertEquals(4L, chat.state.value.owner?.revision)
        assertEquals(QUEUE_STALE, chat.changeQueue(queue, item, QueueAction.Delete))
        assertTrue(server.sentFor("${QUEUE_PREFIX}remove").isEmpty())
        chat.close()
    }

    @Test fun waitingActionsRespectCompactionEditingPlanAndAttachmentBoundaries() {
        val parsed = requireNotNull(OwnerQueue.parse(listing(1, "m"), listOf("queue/content", "queue/send", "queue/replace")))
        val first = parsed.items.single()
        val compact = first.copy(id = 10, lane = Lane.Compact)
        val next = first.copy(id = 11, plain = false, mode = "plan")
        val held = first.copy(id = 12, lane = Lane.Held, mode = "plan")
        val edited = first.copy(id = 13, editing = true)
        val queue = parsed.copy(items = listOf(first, compact, next, held, edited))
        assertFalse(QueueAction.Down in queue.actions(first, "build"))
        assertEquals(listOf(QueueAction.Guide, QueueAction.Delete), queue.actions(next, "build"))
        assertFalse(QueueAction.Send in queue.actions(held, "build"))
        assertTrue(QueueAction.Send in queue.actions(held, "plan"))
        assertTrue(queue.actions(edited, "build").isEmpty())
        val malformed = listing(1, "m")
        val rows = malformed.getJSONArray("items")
        rows.put(rows.getJSONObject(0))
        assertNull(OwnerQueue.parse(malformed, emptyList()))
    }

    private val checkout = Place("app", "/project", "p", "w", "main")
    private val card = Handoff(QueueItem("Fix it", "Todo", true, "card", checkout), "Original", "1:todo")

    @Test fun anIssueOpensOnlyAsAnUnsentDraft() = runTest {
        val issue = card.copy(item = card.item.copy(card = false))
        server.projects = REPO
        server.creation = server.settings.put("sessionId", CREATED)
        val started = mutableListOf<String>()
        val chat = controller(null, Launch(issue, false, { issue }, started::add))
        chat.start()
        advanceUntilIdle()
        assertFalse(chat.send("bypass"))
        chat.create()
        chat.startFromQueue("ignore edits")
        chat.startFromQueue("ignore edits")
        advanceUntilIdle()
        assertEquals(1, server.sentFor(SESSION_NEW).size)
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        assertEquals(Draft(issue.text), chat.state.value.returned)
        assertEquals(listOf(CREATED), started)
        chat.close()
    }

    @Test fun staleCardBlocksEvenWorktreeCreationUntilReviewedAndReconfirmed() = runTest {
        server.projects = REPO
        val updated = card.copy(stamp = "2:review")
        val chat = controller(null, Launch(card, true, { updated }) { error("not started") })
        chat.start()
        advanceUntilIdle()
        chat.startFromQueue("my edits")
        advanceUntilIdle()
        assertEquals(updated, chat.state.value.changedSource)
        chat.acceptChange(card)
        chat.startFromQueue("my edits")
        advanceUntilIdle()
        assertTrue(server.creations.isEmpty())
        assertTrue(server.sentFor(SESSION_NEW).isEmpty())
        chat.close()
    }

    @Test fun cardChangedDuringPreparationReusesTheCreatedCheckoutAfterReview() = runTest {
        server.projects = REPO
        server.creation = server.settings.put("sessionId", CREATED)
        server.createdTree = """{"id":"new","root":"/new","branch":"feature","main":false}"""
        val updated = card.copy(text = "new request")
        val started = mutableListOf<String>()
        var reads = 0
        val launch = Launch(card, true, {
            if (reads++ == 0) {
                server.projects = REPO.replace("[{\"id\":\"w\"", "[${server.createdTree},{\"id\":\"w\"")
                card
            } else updated
        }, started::add)
        val chat = controller(null, launch)
        chat.start()
        advanceUntilIdle()
        chat.startFromQueue("my edits")
        advanceUntilIdle()
        assertEquals(updated, chat.state.value.changedSource)
        assertTrue(started.isEmpty())
        assertEquals("/new", chat.state.value.place?.root)
        chat.close()
        val reopened = controller(null, launch)
        reopened.start()
        advanceUntilIdle()
        assertEquals(updated, reopened.state.value.changedSource)
        reopened.worktree(Fresh())
        assertNull(reopened.state.value.fresh)
        reopened.acceptChange(updated)
        reopened.startFromQueue("my edits")
        advanceUntilIdle()
        assertEquals(1, server.creations.size)
        assertEquals(listOf(CREATED), started)
        assertEquals("/new", server.sentFor(SESSION_NEW).single().getJSONObject("params").getString("cwd"))
        assertEquals(listOf("my edits"), reopened.texts())
        reopened.close()
    }

    @Test fun changingBranchBeforeStartKeepsTheDraftAndRefusesToCreate() = runTest {
        server.projects = REPO
        val chat = controller(null)
        chat.start()
        advanceUntilIdle()
        chat.worktree(Fresh())
        server.projects = REPO.replace("main", "changed")
        assertTrue(chat.send("keep this"))
        advanceUntilIdle()
        assertTrue(server.creations.isEmpty())
        assertTrue(server.sentFor(SESSION_NEW).isEmpty())
        assertEquals(Draft("keep this"), chat.state.value.returned)
        assertNull(chat.state.value.place)
        chat.choose(chat.state.value.places.single())
        advanceUntilIdle()
        assertEquals("changed", chat.state.value.place?.branch)
        chat.close()
    }

    @Test fun worktreeIsCreatedOnceAndRetryUsesTheNewRoot() = runTest {
        server.projects = REPO
        server.createdTree = """{"id":"new","root":"/new","branch":"feature","main":false}"""
        val chat = controller(null)
        chat.start()
        advanceUntilIdle()
        chat.worktree(Fresh(" feature ", "refs/heads/base"))
        assertTrue(server.creations.isEmpty())
        server.refuseNew = true
        chat.create()
        chat.create()
        advanceUntilIdle()
        val (path, body) = server.creations.single()
        assertEquals("/api/n/self/projects/p/worktrees/fresh", path)
        assertEquals("w", body.getString("source"))
        assertEquals("main", body.getString("expected_branch"))
        assertEquals("refs/heads/base", body.getString("base"))
        assertEquals("feature", body.getString("branch"))
        assertEquals("/new", chat.state.value.place?.root)
        assertNull(chat.state.value.fresh)
        server.projects = REPO.replace("[{\"id\":\"w\"", "[${server.createdTree},{\"id\":\"w\"")
        server.refuseNew = false
        chat.create()
        advanceUntilIdle()
        assertEquals(1, server.creations.size)
        assertEquals(listOf("/new", "/new"), server.sentFor(SESSION_NEW).map { it.getJSONObject("params").getString("cwd") })
        assertEquals(CREATED, chat.state.value.sessionId)
        chat.close()
    }

    @Test fun ambiguousCreationRequiresChoosingAgainAndNeverStartsInTheSource() = runTest {
        server.projects = REPO
        server.createdTree = """{"id":"w","root":"/project","branch":"main","main":true}"""
        val chat = controller(null)
        chat.start()
        advanceUntilIdle()
        chat.worktree(Fresh())
        assertTrue(chat.send("keep this"))
        advanceUntilIdle()
        chat.reconnect()
        advanceUntilIdle()
        assertNull(chat.state.value.place)
        assertFalse(chat.send("again"))
        assertEquals(Draft("keep this"), chat.state.value.returned)
        assertEquals(1, server.creations.size)
        assertTrue(server.sentFor(SESSION_NEW).isEmpty())
        chat.close()
    }

    @Test fun aTerminalHeldChatUsesItsHostsSessionSocketButKeepsItsOwnQueue() = runTest {
        val chat = controller(Opening(SESSION, SELF_NODE, "Title", LINKED))
        chat.start()
        advanceUntilIdle()
        assertEquals("/api/acp?node=$LINKED&session=$SESSION", server.sockets.single())
        assertTrue("GET /api/n/$LINKED/sessions/$SESSION" in server.requests)
        assertEquals(Phase.Ready, chat.state.value.phase)
        server.fail()
        advanceUntilIdle()
        assertTrue(chat.send("work"))
        advanceUntilIdle()
        assertEquals(SELF_NODE, chat.state.value.held.single().node)
        chat.close()
    }

    @Test fun modelAndEffortCanChangeWhileAPromptRunsWithoutChangingPermissions() = runTest {
        fun options(model: String, effort: String) = JSONObject("""{"configOptions":[
            {"id":"model","type":"select","currentValue":"$model","options":[{"value":"first"},{"value":"second"}]},
            {"id":"effort","type":"select","currentValue":"$effort","options":[{"value":"low"},{"value":"high"}]},
            {"id":"permissions","type":"select","currentValue":"ask","options":[{"value":"ask"},{"value":"yolo"}]}]}""")
        server.settings = options("first", "low")
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        assertTrue(chat.send("work"))
        advanceUntilIdle()
        assertTrue(chat.state.value.running)
        assertFalse(chat.state.value.canSend)
        chat.configure(PERMISSIONS_OPTION, "yolo")
        chat.configure(MODEL_OPTION, "second")
        chat.configure(EFFORT_OPTION, "high")
        runCurrent()
        val model = server.sentFor(SET_CONFIG_OPTION).single()
        assertEquals(MODEL_OPTION, model.getJSONObject("params").getString("configId"))
        assertTrue(chat.state.value.configuring)
        server.answer(model, options("second", "low"))
        advanceUntilIdle()
        assertFalse(chat.state.value.configuring)
        assertEquals("second", chat.state.value.controls?.option(MODEL_OPTION)?.current)
        chat.configure(EFFORT_OPTION, "high")
        runCurrent()
        val effort = server.sentFor(SET_CONFIG_OPTION).last()
        assertEquals(EFFORT_OPTION, effort.getJSONObject("params").getString("configId"))
        server.answer(effort, options("second", "high"))
        advanceUntilIdle()
        assertEquals("high", chat.state.value.controls?.option(EFFORT_OPTION)?.current)
        assertTrue(chat.state.value.running)
        assertEquals(1, server.sentFor(SESSION_PROMPT).size)
        server.push(JSONObject("""{"method":"$TURN_ENDED","params":{"sessionId":"$SESSION"}}"""))
        server.answer(server.sentFor(SESSION_PROMPT).single())
        advanceUntilIdle()
        chat.configure(MODEL_OPTION, "first")
        advanceUntilIdle()
        assertTrue(chat.state.value.phase is Phase.Offline)
        assertFalse(chat.state.value.configuring)
        assertEquals(3, server.sentFor(SET_CONFIG_OPTION).size)
        chat.close()
    }

    @Test fun aWaitingRequestIsSentAgainOrHandedToAnotherModel() = runTest {
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        chat.sendAgain(null)
        chat.sendAgain("child")
        chat.switchModel("second", "child")
        runCurrent()
        val again = server.sentFor(RETRY_NOW).map { it.getJSONObject("params") }
        assertEquals(listOf(SESSION, SESSION), again.map { it.getString("sessionId") })
        assertEquals(listOf(false, true), again.map { it.has("taskId") })
        val switched = server.sentFor(LIVE_SWITCH).single()
        assertEquals("second", switched.getJSONObject("params").getString("model"))
        assertEquals("child", switched.getJSONObject("params").getString("taskId"))
        advanceUntilIdle()
        assertTrue(chat.state.value.phase == Phase.Ready)
        assertTrue(chat.state.value.notice != null)
        chat.close()
    }

    @Test fun anUnlinkedHolderIsNotAConnectionFailureOrAnOfflineSendTarget() = runTest {
        server.sessionHeld = true
        server.holders = """[{"id":"other","takeOver":true}]"""
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        assertTrue((chat.state.value.phase as Phase.Offline).held)
        assertFalse((chat.state.value.phase as Phase.Offline).reason.contains("web app"))
        assertFalse(chat.send("not yet"))
        server.holders = """[{"id":"$SESSION","takeOver":true}]"""
        chat.reconnect()
        advanceUntilIdle()
        assertTrue((chat.state.value.phase as Phase.Offline).reason.contains("web app"))
        assertEquals(2, server.sentFor(SESSION_LOAD).size)
        server.sessionHeld = false
        chat.reconnect()
        advanceUntilIdle()
        assertEquals(Phase.Ready, chat.state.value.phase)
        chat.close()
    }

    @Test fun remoteChoicesReconnectToThatNodeAndRecheckItsPolicy() = runTest {
        server.nodes = """[{"id":"$LINKED","label":"Laptop","kind":"remote","online":true,"scopes":["sessions"],"instances":[{"policy":{"paused":false,"allow_new_sessions":true}}]}]"""
        val chat = controller(null)
        chat.start()
        advanceUntilIdle()
        chat.choose(chat.state.value.places.single { it.node == LINKED })
        advanceUntilIdle()
        assertEquals("/api/acp?node=$LINKED", server.sockets.last())
        server.nodes = server.nodes.replace("\"paused\":false", "\"paused\":true")
        chat.create()
        advanceUntilIdle()
        assertNull(chat.state.value.place)
        assertTrue(server.sentFor(SESSION_NEW).isEmpty())
        chat.close()
    }

    @Test fun offlineFileSurvivesRestartCapabilityChangesEditingAndRetry() = runTest {
        val files = listOf(Attachment("ab9b5578-52b5-48a1-882b-0971be606aa5", "note.txt", "text/plain", "saved", 5))
        server.prompts.put("embeddedContext", true)
        val original = controller()
        original.start()
        advanceUntilIdle()
        server.fail()
        advanceUntilIdle()
        assertTrue(original.send("", files))
        advanceUntilIdle()
        original.close()
        server.prompts = JSONObject()
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        val pending = chat.state.value.held.single()
        assertEquals(files, pending.files)
        chat.resend(pending, requireNotNull(chat.state.value.controls))
        advanceUntilIdle()
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        chat.takeBack(pending, true)
        advanceUntilIdle()
        assertEquals(Draft(files = files), chat.state.value.returned)
        assertFalse(chat.send("edited", files))
        server.prompts.put("embeddedContext", true)
        server.retry = true
        chat.reconnect()
        advanceUntilIdle()
        assertTrue(chat.send("edited", files))
        advanceUntilIdle()
        assertEquals("saved", (chat.state.value.entries.single() as Message).sent?.files?.single()?.text)
        val request = server.sentFor(SESSION_PROMPT).single().getJSONObject("params")
        val blocks = request.getJSONArray("prompt")
        assertEquals("edited", blocks.getJSONObject(0).getString("text"))
        assertEquals("saved", blocks.getJSONObject(1).getJSONObject("resource").getString("text"))
        chat.reconnect()
        advanceUntilIdle()
        assertEquals(2, server.sentFor(SESSION_PROMPT).size)
        assertEquals(request.toString(), server.sentFor(SESSION_PROMPT).last().getJSONObject("params").toString())
        chat.close()
    }

    @Test fun attachmentsReturnIntactWhenNewSessionNeedsPermissionReview() = runTest {
        server.prompts.put("embeddedContext", true)
        val files = listOf(Attachment("ab9b5578-52b5-48a1-882b-0971be606aa5", "note.txt", "text/plain", "saved", 5))
        val chat = controller(null)
        chat.start()
        advanceUntilIdle()
        assertTrue(chat.send("review", files))
        advanceUntilIdle()
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        assertEquals(Draft("review", files), chat.state.value.returned)
        chat.close()
    }

    @Test fun pdfNeedsBothResourceAndPdfCapabilities() {
        val prompts = JSONObject().put("embeddedContext", true)
        assertFalse(AttachmentSupport.parse(prompts, false).pdf)
        assertTrue(AttachmentSupport.parse(prompts, true).pdf)
        assertFalse(AttachmentSupport.parse(prompts.put("embeddedContext", "true"), true).pdf)
    }

    @Test fun clearComposerOnlyAfterTheWholeDraftIsSaved() = runTest {
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        var clears = 0
        assertTrue(chat.send("x".repeat(MAX_TEXT_BYTES + 1)) { clears++ })
        advanceUntilIdle()
        assertEquals(TEXT_TOO_LARGE, chat.state.value.notice)
        assertNull(chat.state.value.returned)
        assertEquals(0, clears)
        assertTrue(chat.send("shorter") { clears++ })
        assertEquals(0, clears)
        advanceUntilIdle()
        assertEquals(1, clears)
        assertEquals("shorter", chat.state.value.pending.single().text)
        chat.close()
    }

    @Test fun queuedMessagesSurviveProcessDeathAndWaitForThePreviousReply() = runTest {
        val original = controller()
        original.start()
        advanceUntilIdle()
        server.fail()
        advanceUntilIdle()
        for (text in listOf("first", "second", "remove", "edit")) {
            assertTrue(original.send(text))
            advanceUntilIdle()
        }
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        original.takeBack(original.state.value.held.last(), true)
        advanceUntilIdle()
        assertEquals(Draft("edit"), original.state.value.returned)
        original.takeBack(original.state.value.held.last(), false)
        advanceUntilIdle()
        val queued = original.state.value.pending
        original.close()
        val other = controller(Opening(SESSION, "other", "Other"))
        other.start()
        advanceUntilIdle()
        assertTrue(other.state.value.pending.isEmpty())
        other.close()
        val restored = controller()
        restored.start()
        advanceUntilIdle()
        val first = server.sentFor(SESSION_PROMPT).single()
        assertEquals(queued.first().promptId, first.getJSONObject("params").getJSONObject("_meta").getString("promptId"))
        server.push(JSONObject("""{"method":"$TURN_STARTED","params":{"sessionId":"$SESSION","promptId":"${queued.first().promptId}"}}"""))
        advanceUntilIdle()
        assertEquals(listOf(queued.last()), restored.state.value.pending)
        assertEquals(1, server.sentFor(SESSION_PROMPT).size)
        server.answer(first)
        advanceUntilIdle()
        assertEquals(listOf("first", "second"), restored.texts())
        server.answer(server.sentFor(SESSION_PROMPT).last())
        advanceUntilIdle()
        assertTrue(restored.state.value.pending.isEmpty())
        restored.close()
    }

    @Test fun onlyRetryCapableConnectionsMayResendAutomaticallyAndReuseBothIds() = runTest {
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        chat.send("once")
        advanceUntilIdle()
        val sent = server.sentFor(SESSION_PROMPT).single().getJSONObject("params")
        server.fail()
        advanceUntilIdle()
        chat.resume()
        advanceUntilIdle()
        assertEquals(Delivery.Uncertain, chat.state.value.held.single().delivery)
        assertEquals(1, server.sentFor(SESSION_PROMPT).size)
        server.retry = true
        chat.reconnect()
        advanceUntilIdle()
        assertEquals(2, server.sentFor(SESSION_PROMPT).size)
        assertEquals(sent.toString(), server.sentFor(SESSION_PROMPT).last().getJSONObject("params").toString())
        val id = sent.getJSONObject("_meta").getJSONObject("caudra").getString("messageId")
        server.replay = listOf(chunk("user_message_chunk", "once", id))
        chat.reconnect()
        advanceUntilIdle()
        assertTrue(chat.state.value.pending.isEmpty())
        assertEquals(2, server.sentFor(SESSION_PROMPT).size)
        assertEquals(listOf("once"), chat.texts())
        chat.close()
    }

    @Test fun changedPermissionsAndRefusalsNeverDrainWithoutReview() = runTest {
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        val before = requireNotNull(chat.state.value.controls)
        server.fail()
        advanceUntilIdle()
        chat.send("review first")
        advanceUntilIdle()
        server.settings = JSONObject()
        chat.resume()
        advanceUntilIdle()
        val entry = chat.state.value.held.single()
        chat.resend(entry, before)
        advanceUntilIdle()
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        chat.resend(entry, requireNotNull(chat.state.value.controls))
        advanceUntilIdle()
        val frame = server.sentFor(SESSION_PROMPT).single()
        server.push(JSONObject().put("id", frame.get("id")).put("error", JSONObject().put("message", REFUSED)))
        advanceUntilIdle()
        assertEquals(Delivery.Rejected, chat.state.value.held.single().delivery)
        assertTrue(chat.state.value.entries.isEmpty())
        server.retry = true
        server.settings = FakeServer().settings
        chat.reconnect()
        advanceUntilIdle()
        assertEquals(1, server.sentFor(SESSION_PROMPT).size)
        chat.close()
    }

    @Test fun reconnectWhileManagingTheQueueWaitsForDismissal() = runTest {
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        server.fail()
        advanceUntilIdle()
        chat.send("drop this")
        advanceUntilIdle()
        chat.send("send this")
        advanceUntilIdle()
        chat.manage(true)
        chat.resume()
        advanceUntilIdle()
        chat.takeBack(chat.state.value.held.first(), false)
        advanceUntilIdle()
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        chat.manage(false)
        advanceUntilIdle()
        assertEquals(listOf("send this"), chat.texts())
        chat.close()
    }

    @Test fun replayStaysHiddenAcrossBatchesUntilAcknowledgedEvenWithoutPagingSupport() = runTest {
        server.holdLoad = true
        server.replay = List(425) { chunk("user_message_chunk", "message $it", "id$it") }
        val chat = controller()
        chat.start()
        runCurrent()
        val load = server.sentFor(SESSION_LOAD).single()
        val meta = load.getJSONObject("params").getJSONObject("_meta").getJSONObject("caudra")
        assertTrue(meta.getJSONObject("transcript").getBoolean("tail"))
        assertTrue(chat.texts().isEmpty())
        server.answer(load, server.settings)
        runCurrent()
        assertEquals(List(425) { "message $it" }, chat.texts())
        assertNull(chat.state.value.history)
        server.push(server.update(chunk("agent_message_chunk", "live")))
        runCurrent()
        assertEquals("live", chat.texts().last())
        chat.close()
    }

    @Test fun failedReconnectNeverReplacesVisibleMessagesWithPartialReplay() = runTest {
        server.replay = listOf(chunk("user_message_chunk", "original"))
        val chat = controller()
        chat.start()
        runCurrent()
        server.holdLoad = true
        server.replay = listOf(chunk("user_message_chunk", "partial"))
        chat.reconnect()
        runCurrent()
        assertEquals(listOf("original"), chat.texts())
        server.fail()
        runCurrent()
        assertTrue(chat.state.value.phase is Phase.Offline)
        assertEquals(listOf("original"), chat.texts())
        chat.close()
    }

    private fun FakeServer.tail() {
        settings.put("_meta", JSONObject("""{"caudra":{"features":["session/transcript"],"transcript":{"total":102,"start":100,"end":102,"prevCursor":100,"snapshotId":"v1"}}}"""))
        replay = listOf(chunk("user_message_chunk", "recent"), chunk("agent_message_chunk", "live", "a"))
    }

    private fun page() = JSONObject("""{"snapshotId":"v1","snapshotChanged":false,"start":0,"end":100,"total":103,"prevCursor":null}""")
        .put("updates", JSONArray().put(chunk("user_message_chunk", "early")).put(chunk("agent_message_chunk", "old", "a")))

    @Test fun earlierPageKeepsLiveChangesAndDistinctAnonymousMessages() = runTest {
        server.tail()
        val chat = controller()
        chat.start()
        runCurrent()
        chat.earlier()
        chat.earlier()
        runCurrent()
        val request = server.sentFor(SESSION_TRANSCRIPT).single()
        val params = request.getJSONObject("params")
        assertEquals(SESSION, params.getString("sessionId"))
        assertEquals(100, params.getInt("cursor"))
        assertEquals("v1", params.getString("snapshotId"))
        server.push(server.update(chunk("agent_message_chunk", " reply", "a")))
        server.answer(request, page())
        advanceUntilIdle()
        assertEquals(listOf("early", "recent", "live reply"), chat.texts())
        assertNull(chat.state.value.history)
        chat.close()
    }

    @Test fun invalidPagesCanBeRetriedAndChangesReloadTheTail() = runTest {
        server.tail()
        val chat = controller()
        chat.start()
        runCurrent()
        chat.earlier()
        runCurrent()
        server.answer(server.sentFor(SESSION_TRANSCRIPT).single(), page().put("snapshotId", "wrong"))
        runCurrent()
        assertEquals(History(100, "v1", failed = true), chat.state.value.history)
        assertEquals(listOf("recent", "live"), chat.texts())
        chat.earlier()
        runCurrent()
        server.replay = listOf(chunk("user_message_chunk", "new snapshot"))
        server.settings.remove("_meta")
        server.answer(server.sentFor(SESSION_TRANSCRIPT).last(), page().put("snapshotChanged", true))
        advanceUntilIdle()
        assertEquals(2, server.sentFor(SESSION_LOAD).size)
        assertEquals(listOf("new snapshot"), chat.texts())
        assertNull(chat.state.value.history)
        chat.close()
    }

    @Test fun delayedPageCannotOverwriteAReconnectedChat() = runTest {
        server.tail()
        val chat = controller()
        chat.start()
        runCurrent()
        chat.earlier()
        runCurrent()
        val request = server.sentFor(SESSION_TRANSCRIPT).single()
        chat.reconnect()
        runCurrent()
        server.answer(request, page())
        advanceUntilIdle()
        assertEquals(History(100, "v1"), chat.state.value.history)
        assertEquals(listOf("recent", "live"), chat.texts())
        chat.close()
    }

    @Test fun anIncompleteTailFallsBackUntilEveryPageIsKnown() = runTest {
        server.tail()
        server.replay = listOf(planUpdate(JSONArray().put(todoItem(PLAN_STEP, "pending"))))
        val chat = controller()
        chat.start()
        runCurrent()
        assertNull(chat.state.value.progress)
        chat.earlier()
        runCurrent()
        server.answer(server.sentFor(SESSION_TRANSCRIPT).single(), page())
        advanceUntilIdle()
        assertEquals(listOf(PLAN_STEP), todoTexts(chat.state.value.progress))
        chat.close()
    }

    @Test fun anEarlierPageHoldsTheListAnIncompleteTailLacks() = runTest {
        server.tail()
        server.replay = listOf(planUpdate(JSONArray().put(todoItem(PLAN_STEP, "pending"))))
        val chat = controller()
        chat.start()
        runCurrent()
        chat.earlier()
        runCurrent()
        server.answer(server.sentFor(SESSION_TRANSCRIPT).single(), page().put("updates", JSONArray().put(todoWritten("todos-1", firstList()))))
        advanceUntilIdle()
        assertEquals(contents(firstList()), todoTexts(chat.state.value.progress))
        chat.close()
    }

    @Test fun theNewestListSurvivesEarlierPagesAndOtherSessionsUntilClearedOrReloaded() = runTest {
        server.tail()
        server.replay = listOf(todoWritten("todos-2", secondList()))
        val chat = controller()
        chat.start()
        runCurrent()
        assertEquals(contents(secondList()), todoTexts(chat.state.value.progress))
        chat.earlier()
        runCurrent()
        server.answer(server.sentFor(SESSION_TRANSCRIPT).single(), page().put("updates", JSONArray().put(todoWritten("todos-1", firstList()))))
        advanceUntilIdle()
        assertEquals(contents(secondList()), todoTexts(chat.state.value.progress))
        server.push(server.update(todoWritten("child-todos", firstList()), session = "$SESSION/child"))
        runCurrent()
        assertEquals(contents(secondList()), todoTexts(chat.state.value.progress))
        server.push(server.update(todoWritten("todos-3", JSONArray())))
        runCurrent()
        assertEquals(0, chat.state.value.progress?.total)
        server.settings.remove("_meta")
        server.replay = listOf(planUpdate(JSONArray().put(todoItem(PLAN_STEP, "pending"))))
        chat.reconnect()
        advanceUntilIdle()
        assertEquals(listOf(PLAN_STEP), todoTexts(chat.state.value.progress))
        chat.close()
    }

    @Test fun loadsASessionThenStreamsAPromptToItsEnd() = runTest {
        server.replay = listOf(chunk("user_message_chunk", "hi", "m1"), chunk("agent_message_chunk", "hello", "m2"))
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        assertEquals(Phase.Ready, chat.state.value.phase)
        assertEquals(listOf("/api/acp?node=self"), server.sockets)
        assertEquals(listOf(ACP_PROTOCOL, "${TICKET_PROTOCOL_PREFIX}t1"), server.protocols)
        assertEquals(listOf("POST $TICKET_PATH", "GET /api/n/self/sessions/$SESSION"), server.requests)
        assertEquals(PROJECT_ROOT, server.sentFor(SESSION_LOAD).single().getJSONObject("params").getString("cwd"))
        assertEquals(listOf("hi", "hello"), chat.texts())

        assertTrue(chat.send("  next  "))
        advanceUntilIdle()
        val prompt = server.sentFor(SESSION_PROMPT).single().getJSONObject("params")
        val message = prompt.getJSONObject("_meta").getJSONObject("caudra").getString("messageId")
        assertTrue(message.matches(Regex("msg_[0-7][0-9a-hjkmnp-tv-z]{25}")))
        assertEquals("next", prompt.getJSONArray("prompt").getJSONObject(0).getString("text"))
        assertTrue(chat.state.value.running)
        assertFalse(chat.send("again"))

        server.push(server.update(chunk("agent_message_chunk", "par", "m4")))
        server.push(server.update(chunk("agent_message_chunk", "tial", "m4")))
        server.push(server.update(chunk("agent_message_chunk", "elsewhere"), session = "other"))
        advanceUntilIdle()
        assertEquals(listOf("hi", "hello", "next", "partial"), chat.texts())

        chat.stop()
        assertEquals(SESSION, server.sentFor(SESSION_CANCEL).single().getJSONObject("params").getString("sessionId"))
        assertTrue(chat.state.value.stopping)
        server.answer(server.sentFor(SESSION_PROMPT).single(), JSONObject().put("stopReason", "cancelled"))
        advanceUntilIdle()
        assertFalse(chat.state.value.running)
        assertFalse(chat.state.value.stopping)
        chat.close()
    }

    @Test fun aNewChatStartsItsSessionInTheChosenProject() = runTest {
        server.creation = JSONObject("""{"sessionId":"$CREATED","configOptions":[{"id":"permissions","type":"select","currentValue":"ask","options":[]}]}""")
        val chat = controller(null)
        chat.start()
        advanceUntilIdle()
        assertEquals(listOf(Place("app", PROJECT_ROOT, "p")), chat.state.value.places)
        assertTrue(chat.send("build it"))
        advanceUntilIdle()
        assertEquals(PROJECT_ROOT, server.sentFor(SESSION_NEW).single().getJSONObject("params").getString("cwd"))
        assertEquals(CREATED, server.sentFor(SESSION_PROMPT).single().getJSONObject("params").getString("sessionId"))
        assertEquals(CREATED, chat.state.value.sessionId)
        chat.close()
    }

    private fun options(model: String, effort: String = "low", permissions: String = "ask") = JSONObject().put("configOptions", JSONArray("""[
        {"id":"model","type":"select","currentValue":"$model","options":[{"value":"a/one"},{"value":"b/two"}]},
        {"id":"effort","type":"select","currentValue":"$effort","options":[{"value":"low"},{"value":"high"}]},
        {"id":"permissions","type":"select","currentValue":"$permissions","options":[{"value":"ask"},{"value":"yolo"}]}]"""))

    private fun catalog(vararg models: String) = JSONObject().put("defaultModel", models.first()).put("models", JSONArray(models.map {
        JSONObject().put("id", it).put("efforts", JSONArray(listOf("low", "high")))
    }))

    private fun TestScope.starting(choices: StartChoices = memoryChoices()): ChatController {
        server.catalog = catalog("a/one", "b/two")
        val chat = controller(null, choices = choices)
        chat.start()
        advanceUntilIdle()
        return chat
    }

    @Test fun startChoicesAreSetAndConfirmedBeforeTheFirstPrompt() = runTest {
        val choices = memoryChoices()
        val chat = starting(choices)
        chat.configure(MODEL_OPTION, "b/two")
        chat.configure(EFFORT_OPTION, "high")
        chat.configure(PERMISSIONS_OPTION, "yolo")
        assertTrue(server.sentFor(SET_CONFIG_OPTION).isEmpty())
        server.creation = options("b/two").put("sessionId", CREATED)
        assertTrue(chat.send("build it"))
        runCurrent()
        assertEquals("b/two", server.sentFor(SESSION_NEW).single().getJSONObject("params").getJSONObject("_meta").getJSONObject("caudra").getString("model"))
        server.answer(server.sentFor(SET_CONFIG_OPTION).single(), options("b/two", "high"))
        runCurrent()
        val last = server.sentFor(SET_CONFIG_OPTION).last()
        assertEquals(PERMISSIONS_OPTION, last.getJSONObject("params").getString("configId"))
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        server.answer(last, options("b/two", "high", "yolo"))
        runCurrent()
        assertEquals(1, server.sentFor(SESSION_PROMPT).size)
        assertNull(chat.state.value.notice)
        chat.close()
        val next = starting(choices)
        assertEquals("YOLO (elevated) · b/two · high", next.state.value.start?.startSummary)
        next.close()
    }

    @Test fun anUnconfirmedStartChoiceReturnsTheDraft() = runTest {
        val refusals = listOf<Pair<String, (JSONObject) -> Unit>>(
            EFFORT_OPTION to { server.answer(it, options("a/one")) },
            PERMISSIONS_OPTION to { server.push(JSONObject().put("id", it.get("id")).put("error", JSONObject().put("code", -32000).put("message", REFUSED))) },
        )
        for ((option, refuse) in refusals) {
            server.sent.clear()
            val chat = starting()
            chat.configure(option, if (option == EFFORT_OPTION) "high" else "yolo")
            server.creation = options("a/one").put("sessionId", CREATED)
            assertTrue(chat.send("build it"))
            runCurrent()
            refuse(server.sentFor(SET_CONFIG_OPTION).single())
            runCurrent()
            assertEquals(Draft("build it"), chat.state.value.returned)
            assertTrue(chat.state.value.notice!!.startsWith("Couldn’t set"))
            assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
            chat.close()
        }
    }

    @Test fun aSessionOnAnotherModelOrElevatedUnaskedIsReviewedFirst() = runTest {
        val chosen = starting()
        chosen.configure(MODEL_OPTION, "b/two")
        server.creation = options("a/one").put("sessionId", CREATED)
        chosen.send("build it")
        advanceUntilIdle()
        assertEquals(Draft("build it"), chosen.state.value.returned)
        chosen.close()
        val followed = starting()
        server.creation = options("a/one", permissions = "yolo").put("sessionId", CREATED)
        followed.send("build it")
        advanceUntilIdle()
        assertEquals(Draft("build it"), followed.state.value.returned)
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        followed.close()
    }

    @Test fun aLastSessionWhoseProjectIsGonePassesNothingOn() = runTest {
        val choices = memoryChoices()
        val ran = memoryChoices().apply { choose("self", null, PERMISSIONS_OPTION, "yolo") }
        choices.used("self", "self/gone", ran.controls("self", ModelCatalog.parse(catalog("b/two"))))
        val repeat = choices.like("self/gone")
        assertTrue(repeat.controls("self", null).elevated)
        val chat = starting(repeat)
        assertFalse(chat.state.value.start!!.elevated)
        chat.close()
    }

    @Test fun aChangedCatalogUpdatesTheStartChoices() = runTest {
        val chat = starting()
        chat.configure(MODEL_OPTION, "b/two")
        server.push(JSONObject().put("method", MODELS_CHANGED).put("params", catalog("c/three")))
        runCurrent()
        val model = chat.state.value.start?.option(MODEL_OPTION)
        assertEquals(NODE_DEFAULT, model?.current)
        assertTrue(model?.description!!.contains("b/two"))
        chat.close()
    }

    @Test fun missingControlsReturnTheFirstPromptForReview() = runTest {
        val chat = controller(null)
        chat.start()
        advanceUntilIdle()
        chat.send("build it")
        advanceUntilIdle()
        assertTrue(chat.state.value.controls!!.elevated)
        assertEquals(Draft("build it"), chat.state.value.returned)
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        chat.close()
    }

    @Test fun blankCreationIsExplicitAndNeverPrompts() = runTest {
        val chat = controller(null)
        chat.start()
        advanceUntilIdle()
        assertTrue(server.sentFor(SESSION_NEW).isEmpty())
        chat.create()
        chat.create()
        advanceUntilIdle()
        assertEquals(1, server.sentFor(SESSION_NEW).size)
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        assertEquals(CREATED, chat.state.value.sessionId)
        chat.close()
    }

    @Test fun aPromptThatNeverReachedASessionGoesBackToTheComposer() = runTest {
        server.refuseNew = true
        val chat = controller(null)
        chat.start()
        advanceUntilIdle()
        chat.send("build it")
        advanceUntilIdle()
        assertEquals(Draft("build it"), chat.state.value.returned)
        assertEquals(REFUSED, chat.state.value.notice)
        assertTrue(server.sentFor(SESSION_PROMPT).isEmpty())
        chat.close()
    }

    @Test fun grantsNeedAFaithfulReviewSeenToItsEnd() = runTest {
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        server.push(JSONObject().put("id", 7).put("method", REQUEST_PERMISSION).put("params", permissionParams(shellCall(withTargets = false))))
        advanceUntilIdle()
        val unfaithful = chat.state.value.asks.single() as PermissionAsk
        assertFalse(chat.select(unfaithful, unfaithful.allowOnce!!, reviewed = true))
        assertTrue(server.answers().isEmpty())
        assertTrue(chat.select(unfaithful, unfaithful.denyOnce!!, reviewed = false))
        assertEquals("no", server.answers().single().getJSONObject("result").getJSONObject("outcome").getString("optionId"))

        server.push(JSONObject().put("id", 8).put("method", REQUEST_PERMISSION).put("params", permissionParams(shellCall())))
        advanceUntilIdle()
        val faithful = chat.state.value.asks.single() as PermissionAsk
        assertFalse(chat.select(faithful, faithful.allowOnce!!, reviewed = false))
        assertTrue(chat.select(faithful, faithful.allowOnce!!, reviewed = true))
        assertEquals(8, server.answers().last().getInt("id"))
        assertTrue(chat.state.value.asks.isEmpty())
        chat.close()
    }

    @Test fun asksWithdrawnOrLostAreNeverAnswered() = runTest {
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        server.push(JSONObject().put("id", 7).put("method", REQUEST_PERMISSION).put("params", permissionParams(shellCall())))
        server.push(JSONObject().put("id", 9).put("method", "_caudra/unknown").put("params", JSONObject()))
        advanceUntilIdle()
        assertEquals(METHOD_NOT_FOUND, server.sent.single { it.has("error") }.getJSONObject("error").getInt("code"))
        server.push(JSONObject().put("method", REQUEST_RESOLVED).put("params", JSONObject().put("requestId", 7)))
        advanceUntilIdle()
        assertTrue(chat.state.value.asks.isEmpty())

        server.push(JSONObject().put("id", 10).put("method", REQUEST_PERMISSION).put("params", permissionParams(shellCall())))
        advanceUntilIdle()
        val ask = chat.state.value.asks.single()
        server.fail()
        advanceUntilIdle()
        assertTrue(chat.state.value.phase is Phase.Offline)
        assertTrue(chat.state.value.asks.isEmpty())
        assertFalse(chat.dismiss(ask))
        assertTrue(server.answers().isEmpty())
        chat.close()
    }

    @Test fun identicalRequestsNeverInheritApprovalOrConfirmation() = runTest {
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        fun ask(session: String = SESSION, replaced: Boolean = false) {
            val params = permissionParams(shellCall(), replaced).put("sessionId", session)
            server.push(JSONObject().put("id", 7).put("method", REQUEST_PERMISSION).put("params", params))
        }
        ask("other")
        advanceUntilIdle()
        assertTrue(chat.state.value.asks.isEmpty())
        ask()
        advanceUntilIdle()
        val old = chat.state.value.asks.single() as PermissionAsk
        ask()
        advanceUntilIdle()
        val next = chat.state.value.asks.single() as PermissionAsk
        assertFalse(chat.select(old, old.allowOnce!!, reviewed = true))
        assertFalse(chat.select(next, next.lasting.single(), reviewed = true))
        assertFalse(chat.select(next, next.lasting.single(), reviewed = false, confirmed = true))
        assertTrue(chat.select(next, next.lasting.single(), reviewed = true, confirmed = true))
        ask(replaced = true)
        advanceUntilIdle()
        assertTrue(chat.state.value.asks.isEmpty())
        assertEquals("cancelled", server.answers().last().getJSONObject("result").getJSONObject("outcome").getString("outcome"))
        chat.close()
    }

    @Test fun deferredDismissalIsLocalAndUndockedQuestionsStayHidden() = runTest {
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        fun ask(docked: Boolean) {
            val params = JSONObject("""{"sessionId":"s1","question":{"request_id":"q","questions":[{"question":"Which?"}],"delivery":{"kind":"deferred","task_id":"t","docked":$docked}}}""")
            server.push(JSONObject().put("id", 7).put("method", NATIVE_QUESTION).put("params", params))
        }
        ask(false)
        advanceUntilIdle()
        assertTrue(chat.state.value.asks.isEmpty())
        ask(true)
        advanceUntilIdle()
        assertTrue(chat.dismiss(chat.state.value.asks.single()))
        assertTrue(chat.state.value.asks.isEmpty())
        assertTrue(server.answers().isEmpty())
        chat.close()
    }

    @Test fun backgroundingInvalidatesAReviewedRequestBeforeSocketClosure() = runTest {
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        val request = JSONObject().put("id", 7).put("method", REQUEST_PERMISSION).put("params", permissionParams(shellCall()))
        server.push(request)
        advanceUntilIdle()
        val old = chat.state.value.asks.single() as PermissionAsk
        chat.pause()
        assertTrue(chat.state.value.asks.isEmpty())
        chat.resume()
        advanceUntilIdle()
        server.push(request)
        advanceUntilIdle()
        assertEquals(2, server.sockets.size)
        assertEquals(1, chat.state.value.asks.size)
        assertFalse(chat.select(old, old.allowOnce!!, reviewed = true))
        assertTrue(server.answers().isEmpty())
        chat.close()
    }

    @Test fun resumingReconnectsAndReloadsALostChat() = runTest {
        server.replay = listOf(chunk("agent_message_chunk", "hello", "m2"))
        val chat = controller()
        chat.start()
        advanceUntilIdle()
        chat.resume()
        advanceUntilIdle()
        assertEquals(1, server.sockets.size)
        server.fail()
        advanceUntilIdle()
        assertTrue(chat.state.value.phase is Phase.Offline)
        chat.resume()
        advanceUntilIdle()
        assertEquals(2, server.sockets.size)
        assertEquals(Phase.Ready, chat.state.value.phase)
        assertEquals(listOf("hello"), chat.texts())
        assertNull(chat.state.value.notice)
        chat.close()
    }
}
