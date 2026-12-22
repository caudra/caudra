package ai.caudra.android.chat

import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.workspace.Place
import ai.caudra.android.workspace.available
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

private const val VERSION = 1
private const val PROTOCOL = "caudra.incognito"
private const val MAX_BYTES = 1024 * 1024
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
)

private val Place.privatePath get() = "${nodePrefix(node)}/incognito"

internal suspend fun availablePrivate(client: ServerClient, server: Server, place: Place): Boolean =
    availablePrivate(place) { client.request(server, "GET", it) }

internal suspend fun availablePrivate(place: Place, get: suspend (String) -> String): Boolean = try {
    val reply = privateObject(get(place.privatePath))
    reply.length() == 1 && reply.opt("version") == VERSION
} catch (cancelled: CancellationException) {
    throw cancelled
} catch (_: Exception) {
    false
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

private fun PrivateState.request(root: String, question: String): String? {
    if (question.utf8Size() > MAX_QUESTION_BYTES) return null
    val history = JSONArray()
    for (turn in turns) {
        if (turn.error != null) continue
        if (history.length() == MAX_EXCHANGES) return null
        history.put(JSONObject().put("question", turn.question).put("answer", turn.answer))
    }
    return JSONObject().put("version", VERSION).put("cwd", root).put("question", question)
        .put("history", history).toString().takeIf { it.utf8Size() <= MAX_BYTES }
}

internal class PrivateChat(
    val place: Place,
    private val scope: CoroutineScope,
    private val request: suspend (String, String) -> String,
    private val connect: suspend (String, List<String>, WebSocketListener) -> WebSocket,
) {
    constructor(client: ServerClient, server: Server, place: Place, scope: CoroutineScope) : this(
        place, scope,
        { method, path -> client.request(server, method, path) },
        { path, protocols, listener -> client.socket(server, path, protocols, listener) },
    )

    private val mutable = MutableStateFlow(PrivateState())
    val state: StateFlow<PrivateState> = mutable.asStateFlow()
    private var active: Run? = null
    private var cleared = false

    @Synchronized fun draft(text: String) {
        if (cleared) return
        mutable.value = state.value.copy(draft = text, error = null)
    }

    @Synchronized fun send() {
        if (cleared || active != null) return
        val chat = state.value
        val question = chat.draft.trim()
        if (question.isEmpty()) return
        val body = chat.request(place.root, question)
        if (body == null) {
            mutable.value = chat.copy(error = TOO_LARGE)
            return
        }
        val run = Run(body)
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
            .copy(running = false, permissions = emptyList())
    }

    private inner class Run(var body: String?) : WebSocketListener() {
        var socket: WebSocket? = null
        private var remaining = MAX_BYTES.toLong()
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

        override fun onOpen(webSocket: WebSocket, response: Response) = synchronized(this@PrivateChat) {
            if (active !== this || !job.isActive) return@synchronized webSocket.cancel()
            socket = webSocket
            if (response.headers("Sec-WebSocket-Protocol") != listOf(PROTOCOL)) return@synchronized finish(this, INVALID)
            val question = body ?: return@synchronized finish(this, INVALID)
            body = null
            send(question)
            Unit
        }

        override fun onMessage(webSocket: WebSocket, bytes: ByteString) = finish(this, INVALID)

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) = finish(this, INTERRUPTED)

        override fun onClosed(webSocket: WebSocket, code: Int, reason: String) = finish(this, INTERRUPTED)

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = finish(this, INTERRUPTED)

        override fun onMessage(webSocket: WebSocket, text: String) = synchronized(this@PrivateChat) {
            if (active !== this || !job.isActive) return@synchronized
            try {
                require(body == null && socket === webSocket)
                receive(privateObject(text), text.utf8Size())
            } catch (_: Exception) {
                finish(this, INVALID)
            }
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
