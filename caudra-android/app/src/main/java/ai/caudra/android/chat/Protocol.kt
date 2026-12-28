package ai.caudra.android.chat

import ai.caudra.android.spaces.SpaceBlock
import ai.caudra.android.spaces.spaceBlock
import java.net.URLEncoder
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

internal const val ACP_PATH = "/api/acp"
internal const val TICKET_PATH = "/api/acp/ticket"
internal const val ACP_PROTOCOL = "caudra.acp"
internal const val TICKET_PROTOCOL_PREFIX = "caudra.ticket."
internal const val TICKET_FIELD = "ticket"
internal const val SELF_NODE = "self"
internal const val PROTOCOL_VERSION = 1

internal const val INITIALIZE = "initialize"
internal const val SESSION_NEW = "session/new"
internal const val SESSION_LOAD = "session/load"
internal const val SESSION_TRANSCRIPT = "_caudra/session/transcript"
internal const val SESSION_PROMPT = "session/prompt"
internal const val SESSION_CANCEL = "session/cancel"
internal const val SESSION_UPDATE = "session/update"
internal const val STRUCTURED_EVENT = "_caudra/event"
internal const val REQUEST_PERMISSION = "session/request_permission"
internal const val ELICITATION = "elicitation/create"
internal const val NATIVE_QUESTION = "_caudra/question"
internal const val CANCEL_REQUEST = "\$/cancel_request"
internal const val TURN_STARTED = "_caudra/turn/started"
internal const val TURN_ENDED = "_caudra/turn/ended"
internal const val REQUEST_RESOLVED = "_caudra/request/resolved"
internal const val REQUEST_REFUSED = "_caudra/request/refused"
internal const val QUESTION_RESOLVED = "_caudra/question/resolved"
internal const val SESSION_DELIVERY = "_caudra/session/delivery"
internal const val SESSION_RENAMED = "_caudra/session/renamed"
internal const val SESSION_FORK = "_caudra/session/fork"
internal const val SESSION_REWIND = "_caudra/session/rewind"
internal const val SESSION_RETRY = "_caudra/session/retry"
internal const val SESSION_REVERT = "_caudra/session/revert"
internal const val SESSION_UNREVERT = "_caudra/session/unrevert"
internal const val SESSION_REWOUND = "_caudra/session/rewound"
internal const val SESSION_BOUNDARY = "_caudra/session/boundary"
internal const val REVERT_PENDING = "_caudra/session/revertPending"
internal const val RETRY_NOW = "_caudra/session/retryNow"
internal const val LIVE_SWITCH = "_caudra/session/liveSwitch"
internal const val RETRY_NOW_FEATURE = "session/retryNow"
internal const val LIVE_SWITCH_FEATURE = "session/liveSwitch"
internal const val SESSION_CLOSED = "_caudra/session/closed"
internal const val SESSION_HOST_ENDED = "_caudra/session/hostEnded"
internal const val BTW_ASK = "_caudra/btw/ask"
internal const val BTW_CANCEL = "_caudra/btw/cancel"
internal const val BTW_STARTED = "_caudra/btw/started"
internal const val BTW_UPDATE = "_caudra/btw/update"
internal const val BTW_ENDED = "_caudra/btw/ended"

internal const val METHOD_NOT_FOUND = -32601
internal const val NOT_SENT = "The connection to the server is closed."
private const val JSONRPC_VERSION = "2.0"
private const val CLIENT_NAME = "caudra-android"
private const val CLIENT_TITLE = "Caudra Android"
private const val CLIENT_VERSION = "0"
private const val NATIVE_QUESTIONS_CAPABILITY = "caudra/nativeQuestions"
private const val UNSUPPORTED_METHOD = "This client does not handle that request"
private const val LIMIT_REFUSED = "limitRefused"
private const val CONFIRM_PROJECT = "confirmProject"
private const val SPACE_ESCAPE = "%20"
private const val UTF_8 = "UTF-8"

internal fun JSONObject.text(name: String): String? = opt(name) as? String

internal fun JSONObject.objects(name: String): List<JSONObject> {
    val array = optJSONArray(name) ?: return emptyList()
    return (0 until array.length()).mapNotNull { array.optJSONObject(it) }
}

internal fun JSONObject.strings(name: String): List<String> {
    val array = optJSONArray(name) ?: return emptyList()
    return (0 until array.length()).mapNotNull { array.opt(it) as? String }
}

internal fun pathSegment(value: String): String = URLEncoder.encode(value, UTF_8).replace("+", SPACE_ESCAPE)

internal fun socketPath(node: String, sessionId: String?): String {
    val query = if (node == SELF_NODE || sessionId == null) "node=${pathSegment(node)}"
    else "node=${pathSegment(node)}&session=${pathSegment(sessionId)}"
    return "$ACP_PATH?$query"
}

internal fun nodePrefix(node: String): String = "/api/n/${pathSegment(node)}"

internal fun initializeParams(): JSONObject = JSONObject()
    .put("protocolVersion", PROTOCOL_VERSION)
    .put("clientCapabilities", JSONObject().put("_meta", JSONObject()
        .put("caudra/structuredOutput", 1).put(NATIVE_QUESTIONS_CAPABILITY, true)
        .put(CHILD_WORK_CAPABILITY, true).put(CHILD_SESSIONS_CAPABILITY, true)))
    .put("clientInfo", JSONObject().put("name", CLIENT_NAME).put("title", CLIENT_TITLE).put("version", CLIENT_VERSION))

internal fun newSessionParams(cwd: String, model: String?): JSONObject = JSONObject().put("cwd", cwd).put("mcpServers", JSONArray())
    .apply { if (model != null) put("_meta", JSONObject().put("caudra", JSONObject().put("model", model))) }

internal fun loadParams(sessionId: String, cwd: String): JSONObject =
    JSONObject().put("sessionId", sessionId).put("cwd", cwd).put("mcpServers", JSONArray())
        .put("_meta", JSONObject().put("caudra", JSONObject().put("transcript", JSONObject().put("tail", true))))

internal fun promptParams(sessionId: String, promptId: String, messageId: String, text: String, files: List<Attachment> = emptyList()): JSONObject = JSONObject()
    .put("sessionId", sessionId)
    .put("prompt", promptBlocks(text, files))
    .put("_meta", JSONObject().put("promptId", promptId).put("caudra", JSONObject().put("messageId", messageId)))

internal sealed interface RpcId {
    val json: Any

    data class Number(val value: Long) : RpcId {
        override val json: Any get() = value
    }

    data class Text(val value: String) : RpcId {
        override val json: Any get() = value
    }

    companion object {
        fun of(raw: Any?): RpcId? = when (raw) {
            is kotlin.Number -> Number(raw.toLong())
            is String -> Text(raw)
            else -> null
        }
    }
}

internal sealed interface Inbound {
    data class Notification(val method: String, val params: JSONObject) : Inbound
    data class Request(val id: RpcId, val method: String, val params: JSONObject) : Inbound
}

internal class ConnectionLost(message: String) : Exception(message)

/** `limited` is a turn that a limit ended after it took its prompt, and `refusal` what a space blocked in it. */
internal class RpcError(val code: Int, message: String, val limited: Boolean = false, val refusal: SpaceBlock? = null) : Exception(message) {
    companion object {
        fun of(error: JSONObject): RpcError {
            val message = error.text("message").orEmpty()
            val data = error.opt("data")
            val fields = data as? JSONObject
            val kind = fields?.text("kind")
            val reason = (data as? String) ?: fields?.text("details")
            val shown = fields?.takeIf { kind == CONFIRM_PROJECT }?.let(::guessedFolder)
                ?: if (reason == null || reason == message) message else "$message: $reason"
            return RpcError(error.optInt("code"), shown, kind == LIMIT_REFUSED, spaceBlock(fields?.optJSONObject("refusal")))
        }

        private fun guessedFolder(data: JSONObject): String? {
            val project = data.optJSONObject("project")?.text("name") ?: return null
            val space = data.optJSONObject("space")?.text("path") ?: return null
            return "This folder looks like the project \"$project\" in \"$space\". " +
                "Open it in the web UI or in a terminal and say whether it belongs to that project."
        }
    }
}

internal fun parseFrame(text: String): JSONObject? = try {
    JSONObject(text)
} catch (_: JSONException) {
    null
}

internal class RpcPeer(private val write: (String) -> Boolean) {
    private var nextId = 0L
    private val waiting = HashMap<Long, CompletableDeferred<JSONObject>>()
    private var closedBy: Exception? = null

    suspend fun request(method: String, params: JSONObject): JSONObject {
        val id = nextId++
        return submit(id, frame(id, method, params).toString())
    }

    suspend fun preparePrompt(entry: PendingPrompt, worker: CoroutineDispatcher): suspend () -> JSONObject {
        val id = nextId++
        val encoded = withContext(worker) {
            val params = promptParams(entry.session, entry.promptId, entry.messageId, entry.text, entry.files)
            frame(id, SESSION_PROMPT, params).toString()
        }
        return { submit(id, encoded) }
    }

    private suspend fun submit(id: Long, encoded: String): JSONObject {
        closedBy?.let { throw it }
        val answer = CompletableDeferred<JSONObject>()
        waiting[id] = answer
        if (!write(encoded)) {
            waiting.remove(id)
            throw ConnectionLost(NOT_SENT)
        }
        try {
            return answer.await()
        } finally {
            waiting.remove(id)
        }
    }

    fun notify(method: String, params: JSONObject): Boolean =
        closedBy == null && write(JSONObject().put("jsonrpc", JSONRPC_VERSION).put("method", method).put("params", params).toString())

    fun respond(id: RpcId, result: JSONObject): Boolean =
        closedBy == null && write(JSONObject().put("jsonrpc", JSONRPC_VERSION).put("id", id.json).put("result", result).toString())

    fun refuse(id: RpcId): Boolean {
        val error = JSONObject().put("code", METHOD_NOT_FOUND).put("message", UNSUPPORTED_METHOD)
        return closedBy == null && write(JSONObject().put("jsonrpc", JSONRPC_VERSION).put("id", id.json).put("error", error).toString())
    }

    fun receive(frame: JSONObject): Inbound? {
        val id = RpcId.of(frame.opt("id"))
        val method = frame.text("method")
        if (method == null) {
            val answer = (id as? RpcId.Number)?.let { waiting.remove(it.value) } ?: return null
            val error = frame.optJSONObject("error")
            if (error != null) answer.completeExceptionally(RpcError.of(error))
            else answer.complete(frame.optJSONObject("result") ?: JSONObject())
            return null
        }
        val params = frame.optJSONObject("params") ?: JSONObject()
        return if (id == null) Inbound.Notification(method, params) else Inbound.Request(id, method, params)
    }

    fun close(cause: Exception) {
        if (closedBy == null) closedBy = cause
        val failed = waiting.values.toList()
        waiting.clear()
        failed.forEach { it.completeExceptionally(cause) }
    }

    private fun frame(id: Long, method: String, params: JSONObject) =
        JSONObject().put("jsonrpc", JSONRPC_VERSION).put("id", id).put("method", method).put("params", params)
}
