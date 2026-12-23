package ai.caudra.android.chat

import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.workspace.Place
import ai.caudra.android.workspace.available
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import okio.utf8Size
import org.json.JSONArray
import org.json.JSONObject

internal const val PRIVATE_TEXT = 1
internal const val PRIVATE_STEPS = 2
private const val PROTOCOL = "caudra.incognito"
private const val MAX_BYTES = 1024 * 1024
private const val MAX_STEP_BYTES = 4 * MAX_BYTES
private const val MAX_NESTING = 128
private const val MAX_QUESTION_BYTES = 64 * 1024
private const val MAX_EXCHANGES = 128
private const val INTERRUPTED = "Disconnected. The question was not resent."
private const val STOPPED = "Stopped"
private const val FAILED = "Could not start this incognito turn. Check the connection and try again."
private const val INVALID = "The machine sent an invalid response."
private const val MOVED = "This checkout changed or is no longer available. Choose where to start again."
private const val TOO_LARGE = "This chat reached its limit. Shorten the question or start a new incognito chat."
private val ticketPattern = Regex("[A-Za-z0-9_-]+")

internal data class PrivateTurn(
    val question: String, val answer: String = "", val tools: List<String> = emptyList(), val error: String? = null,
    val thinking: String = "",
)

internal class PrivatePermission(val id: String, tool: String, detail: String) {
    val tool = tool.takeIf { !jsBlank(it) && safeText(it) } ?: "Unknown tool"
    val detail = detail.takeIf { !jsBlank(it) && safeBlock(it) }.orEmpty()
    val readable = this.tool == tool && this.detail.isNotEmpty()
}

internal data class PrivateState(
    val draft: String = "",
    val turns: List<PrivateTurn> = emptyList(),
    val running: Boolean = false,
    val error: String? = null,
    val permissions: List<PrivatePermission> = emptyList(),
    val prefill: Prefill? = null,
    val wait: RequestWait? = null,
    val controls: ChatControls? = null,
) {
    val yolo get() = controls?.elevated == true
}

internal data class PrivateAccess(val version: Int, val yolo: Boolean? = null)

internal data class PrivateStart(val place: Place, val access: PrivateAccess, val models: ModelCatalog?)

private val Place.privatePath get() = "${nodePrefix(node)}/incognito"

internal suspend fun privateAccess(client: ServerClient, server: Server, place: Place): PrivateAccess? =
    privateAccess(place) { client.request(server, "GET", it) }

internal suspend fun privateAccess(place: Place, get: suspend (String) -> String): PrivateAccess? = try {
    val reply = stepObject(get("${place.privatePath}?versions"))
    val versions = reply.optJSONArray("versions")
    val spoken = if (versions == null) listOf(reply.opt("version")) else (0 until versions.length()).map(versions::opt)
    listOf(PRIVATE_STEPS, PRIVATE_TEXT).firstOrNull { it in spoken }
        ?.let { version -> PrivateAccess(version, (reply.opt("yolo") as? Boolean).takeIf { version == PRIVATE_STEPS }) }
} catch (cancelled: CancellationException) {
    throw cancelled
} catch (_: Exception) {
    null
}

private fun stepObject(text: String): JSONObject {
    require(text.utf8Size() <= MAX_STEP_BYTES)
    var quoted = false
    var escaped = false
    var depth = 0
    for (char in text) {
        when {
            escaped -> escaped = false
            quoted && char == '\\' -> escaped = true
            char == '"' -> quoted = !quoted
            quoted -> continue
            char == '{' || char == '[' -> require(++depth <= MAX_NESTING)
            char == '}' || char == ']' -> depth--
        }
    }
    require(strictJson(text))
    return JSONObject(text)
}

private fun privateObject(text: String): JSONObject {
    require(text.utf8Size() <= MAX_BYTES)
    var quoted = false
    var escaped = false
    var fields = 0
    var opened = false
    for (char in text) {
        when {
            escaped -> escaped = false
            quoted && char == '\\' -> escaped = true
            char == '"' -> quoted = !quoted
            quoted -> continue
            char == '{' -> { require(!opened); opened = true }
            char == '[' -> throw IllegalArgumentException()
            char == ':' -> fields++
        }
    }
    require(opened && strictJson(text))
    return JSONObject(text).also { require(it.length() == fields) }
}

private fun JSONObject.string(name: String): String = requireNotNull(text(name)).also { value ->
    require(value.codePoints().noneMatch { it in 0xd800..0xdfff })
}

private fun JSONObject.count(name: String): Boolean = when (val value = opt(name)) {
    is Int -> value >= 0
    is Long -> value >= 0
    else -> false
}

private class Memory {
    val chat = UUID.randomUUID().toString()
    var items = JSONArray()
}

private fun PrivateState.request(root: String, question: String, memory: Memory?): String? {
    if (question.utf8Size() > MAX_QUESTION_BYTES) return null
    val body = JSONObject().put("version", if (memory == null) PRIVATE_TEXT else PRIVATE_STEPS).put("cwd", root).put("question", question)
    controls?.picked(MODEL_OPTION)?.let { body.put("model", it) }
    controls?.picked(EFFORT_OPTION)?.let { body.put("effort", it) }
    if (yolo) body.put("yolo", true)
    if (memory != null) body.put("items", memory.items).put("chat", memory.chat) else body.put("history", history() ?: return null)
    return body.toString().takeIf { it.utf8Size() <= MAX_BYTES }
}

private fun ChatControls.picked(id: String) = option(id)?.current?.takeIf { it != NODE_DEFAULT }

private fun PrivateState.history(): JSONArray? {
    val history = JSONArray()
    for (turn in turns) {
        if (turn.error != null) continue
        if (history.length() == MAX_EXCHANGES) return null
        history.put(JSONObject().put("question", turn.question).put("answer", turn.answer))
    }
    return history
}

internal class PrivateChat(
    private val start: PrivateStart,
    private val choices: StartChoices,
    private val scope: CoroutineScope,
    private val request: suspend (String, String) -> String,
    private val connect: suspend (String, List<String>, WebSocketListener) -> WebSocket,
) {
    constructor(client: ServerClient, server: Server, start: PrivateStart, choices: StartChoices, scope: CoroutineScope) : this(
        start, choices, scope,
        { method, path -> client.request(server, method, path) },
        { path, protocols, listener -> client.socket(server, path, protocols, listener) },
    )

    val place = start.place
    private val mutable = MutableStateFlow(PrivateState(controls = controls()))
    val state: StateFlow<PrivateState> = mutable.asStateFlow()
    private var memory = if (start.access.version == PRIVATE_STEPS) Memory() else null
    private var active: Run? = null
    private var cleared = false

    @Synchronized fun draft(text: String) {
        if (cleared) return
        mutable.value = state.value.copy(draft = text, error = null)
    }

    private fun controls() = choices.privateControls(place.node, start.models, start.access)

    @Synchronized fun configure(option: String, value: String) {
        if (cleared || state.value.controls?.option(option)?.choice(value) == null) return
        choices.choose(place.node, start.models, option, value, incognito = true)
        mutable.value = state.value.copy(controls = controls())
        active?.steer()
    }

    @Synchronized fun send() {
        if (cleared || active != null) return
        val chat = state.value
        val question = chat.draft.trim()
        if (question.isEmpty()) return
        val body = chat.request(place.root, question, memory)
        if (body == null) {
            mutable.value = chat.copy(error = TOO_LARGE)
            return
        }
        val run = Run(body, chat.yolo)
        active = run
        mutable.value = chat.copy(draft = "", error = null, running = true, turns = chat.turns + PrivateTurn(question))
        run.job.invokeOnCompletion { finish(run, INTERRUPTED) }
        run.job.start()
    }

    @Synchronized fun stop() = finish(active, STOPPED)

    @Synchronized fun interrupt() = finish(active, INTERRUPTED)

    @Synchronized fun clear() {
        cleared = true
        release()
        memory = null
        mutable.value = PrivateState()
    }

    @Synchronized fun decide(ask: PrivatePermission, allow: Boolean, reviewed: Boolean) {
        val run = active ?: return
        val chat = state.value
        if (!run.job.isActive || chat.permissions.none { it === ask } || (allow && (!reviewed || !ask.readable))) return
        val body = JSONObject().put("type", "permission").put("id", ask.id).put("allow", allow)
        if (run.send(body.toString())) mutable.value = chat.copy(permissions = chat.permissions - ask)
    }

    private fun release() {
        val run = active ?: return
        active = null
        run.body = null
        run.job.cancel()
        run.socket?.cancel()
    }

    private fun PrivateState.last(turn: PrivateTurn) = copy(turns = turns.dropLast(1) + turn)

    @Synchronized private fun finish(run: Run?, error: String?, answer: String? = null) {
        if (run == null || active !== run) return
        release()
        val chat = state.value
        val turn = chat.turns.last()
        mutable.value = chat.last(turn.copy(error = error, answer = answer ?: turn.answer))
            .copy(running = false, permissions = emptyList(), prefill = null, wait = null)
    }

    private inner class Run(var body: String?, private var yolo: Boolean) : WebSocketListener() {
        var socket: WebSocket? = null
        private var remaining = MAX_BYTES.toLong()
        private val steps = memory
        private val calls = HashSet<String>()
        private var answering: String? = null
        private var reasoning: String? = null
        val job = scope.launch(start = CoroutineStart.LAZY) {
            try {
                if (!place.available { request("GET", it) }) {
                    finish(this@Run, MOVED)
                    return@launch
                }
                ensureActive()
                val reply = privateObject(request("POST", "${place.privatePath}/ticket"))
                val ticket = reply.string(TICKET_FIELD)
                require(reply.length() == 1 && ticketPattern.matches(ticket))
                ensureActive()
                val protocols = listOf(PROTOCOL, TICKET_PROTOCOL_PREFIX + ticket)
                val opened = connect("${place.privatePath}/connect", protocols, this@Run)
                synchronized(this@PrivateChat) {
                    if (active === this@Run) socket = opened else opened.cancel()
                }
                awaitCancellation()
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                finish(this@Run, FAILED)
            }
        }

        fun send(text: String): Boolean {
            val sent = try {
                socket?.send(text) == true
            } catch (_: Exception) {
                false
            }
            if (!sent) finish(this, INTERRUPTED)
            return sent
        }

        fun steer() {
            val wanted = state.value.yolo
            if (body != null || yolo == wanted) return
            yolo = wanted
            send(JSONObject().put("type", "yolo").put("on", wanted).toString())
        }

        override fun onOpen(webSocket: WebSocket, response: Response) = synchronized(this@PrivateChat) {
            if (active !== this || !job.isActive) return@synchronized webSocket.cancel()
            socket = webSocket
            if (response.headers("Sec-WebSocket-Protocol") != listOf(PROTOCOL)) return@synchronized finish(this, INVALID)
            val question = body ?: return@synchronized finish(this, INVALID)
            body = null
            if (send(question)) steer()
        }

        override fun onMessage(webSocket: WebSocket, bytes: ByteString) = finish(this, INVALID)

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) = finish(this, INTERRUPTED)

        override fun onClosed(webSocket: WebSocket, code: Int, reason: String) = finish(this, INTERRUPTED)

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = finish(this, INTERRUPTED)

        override fun onMessage(webSocket: WebSocket, text: String) = synchronized(this@PrivateChat) {
            if (active !== this || !job.isActive) return@synchronized
            try {
                require(body == null && socket === webSocket)
                if (steps == null) receive(privateObject(text), text.utf8Size()) else step(stepObject(text), steps)
            } catch (_: Exception) {
                finish(this, INVALID)
            }
        }

        private fun keep(text: String): String {
            remaining -= text.utf8Size()
            require(remaining >= 0)
            return text
        }

        private fun step(event: JSONObject, memory: Memory) {
            val chat = state.value
            when (event.string("type")) {
                "session" -> event.optJSONObject("update")?.let { mutable.value = chat.updated(it) }
                "event" -> event.optJSONObject("notification")?.optJSONObject("event")?.let {
                    when (it.text("type")) {
                        PROMPT_PROGRESS -> mutable.value = chat.copy(prefill = chat.prefill.after(it, monotonicMs()))
                        REQUEST_WAIT, RETRY -> mutable.value = chat.copy(wait = requestWait(it, monotonicMs()))
                    }
                }
                "settled" -> {
                    val id = event.string("id")
                    mutable.value = chat.copy(permissions = chat.permissions.filterNot { it.id == id })
                }
                "done" -> {
                    val items = event.optJSONArray("items")
                    receive(event.apply { remove("items") }, 0)
                    if (items != null) memory.items = items
                }
                "permission", "usage", "error" -> receive(event, 0)
            }
        }

        private fun PrivateState.updated(update: JSONObject): PrivateState {
            val turn = turns.last()
            val kind = update.text("sessionUpdate")
            val id = update.text("messageId")
            val text = blockText(update.optJSONObject("content"))
            val next = when (kind) {
                "agent_message_chunk" -> {
                    val gap = if (turn.answer.isNotEmpty() && text.isNotEmpty() && id != answering) "\n\n" else ""
                    if (text.isNotEmpty()) answering = id
                    turn.copy(answer = turn.answer + keep(gap + text))
                }
                "agent_thought_chunk" -> {
                    val gap = if (turn.thinking.isNotEmpty() && text.isNotEmpty() && id != reasoning) "\n\n" else ""
                    if (text.isNotEmpty()) reasoning = id
                    turn.copy(thinking = turn.thinking + keep(gap + text))
                }
                "tool_call" -> {
                    val name = (update.optJSONObject("_meta")?.optJSONObject("caudra")?.text("toolName") ?: update.text("title"))
                        ?.takeIf { !jsBlank(it) && safeText(it) }
                    if (name != null && calls.add(update.string("toolCallId"))) turn.copy(tools = turn.tools + keep(name)) else turn
                }
                else -> return this
            }
            return last(next).copy(prefill = null, wait = null)
        }

        private fun receive(event: JSONObject, bytes: Long) {
            val chat = state.value
            val turn = chat.turns.last()
            val type = event.string("type")
            if (type != "done" && type != "error") {
                remaining -= bytes
                require(remaining >= 0)
            }
            require(event.length() == if (type == "permission" || type == "usage") 4 else 2)
            when (type) {
                "text" -> mutable.value = chat.last(turn.copy(answer = turn.answer + event.string("text")))
                "thinking" -> mutable.value = chat.last(turn.copy(thinking = turn.thinking + event.string("text")))
                "tool" -> {
                    val name = event.string("name")
                    require(!jsBlank(name) && safeText(name))
                    mutable.value = chat.last(turn.copy(tools = turn.tools + name))
                }
                "permission" -> {
                    val id = event.string("id")
                    require(!jsBlank(id) && safeText(id))
                    val ask = PrivatePermission(id, event.string("tool"), event.string("detail"))
                    mutable.value = chat.copy(permissions = chat.permissions.filterNot { it.id == id } + ask)
                }
                "usage" -> {
                    val cost = event.get("cost")
                    require(event.count("input") && event.count("output"))
                    require(cost === JSONObject.NULL || (cost is Number && cost.toDouble().isFinite()))
                }
                "done" -> finish(this, null, event.string("answer").also { require(it.isNotBlank()) })
                "error" -> finish(this, event.string("message").takeIf { !jsBlank(it) && safeText(it) } ?: FAILED)
                else -> finish(this, INVALID)
            }
        }
    }
}
