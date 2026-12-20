package ai.caudra.android.network

import java.io.IOException
import java.text.ParsePosition
import java.text.SimpleDateFormat
import java.util.Locale
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.BufferedSource
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

data class Session(
    val id: String,
    val node: String,
    val title: String,
    val project: String,
    val preview: String,
    val status: String,
    val updated: Long,
    val machine: String = "",
    val cwd: String = "",
    val pinned: Boolean = false,
    val pinOrder: Long? = null,
    val canArrange: Boolean = false,
    val host: String? = null,
)

private const val SELF = "self"
private const val IDLE = "idle"
private const val LIST_FAILED = "Could not read the session list."
private const val EVENT_LIMIT = 4L * 1024 * 1024
private const val LIST_TIMEOUT_MS = 30_000L
private const val LINKED_BUDGET_MS = 2_000L
private const val LINKED_WORKERS = 3
internal val nodeId = Regex("node_[0-7][0-9a-hjkmnp-tv-z]{25}|[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]")
private val whitespace = Regex("\\s+")
private val timestamp = Regex("""(.{19})(?:\.(\d+))?(Z|[+-]\d\d:\d\d)""")

private fun JSONObject.textField(key: String) = (opt(key) as? String)?.takeIf(String::isNotBlank)

private class SessionPage(private val node: String, private val machine: String) {
    var canArrange = false
    private val date = SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss.SSSXXX", Locale.US).apply { isLenient = false }

    private fun millis(input: String): Long {
        val (time, fraction, zone) = timestamp.matchEntire(input)?.destructured ?: return 0
        val normalized = "$time.${fraction.take(3).padEnd(3, '0')}$zone"
        return date.parse(normalized, ParsePosition(0))?.time ?: 0
    }

    fun parse(row: JSONObject, archived: Boolean): Session? {
        val id = row.getString("sessionId")
        val meta = row.optJSONObject("_meta")?.optJSONObject("caudra")
        if ((meta?.isNull("archivedAt") == false) != archived || meta?.opt("incognito") == true) return null
        val first = meta?.textField("firstPrompt")
        val title = row.textField("title") ?: first ?: id
        val prompt = (meta?.textField("lastPrompt") ?: first)?.takeUnless { it.equals(title, true) }
        val preview = meta?.textField("lastReply") ?: prompt.orEmpty()
        val cwd = row.textField("cwd").orEmpty()
        val project = cwd.trimEnd('/', '\\').substringAfterLast('/').substringAfterLast('\\')
        return Session(id, node, title, project, preview.replace(whitespace, " ").trim(), IDLE,
            millis(row.optString("updatedAt")), machine, cwd, meta?.opt("pinned") == true,
            (meta?.opt("pinOrder") as? Number)?.toLong(), canArrange)
    }
}

private class Listing(node: String, machine: String, private val archived: Boolean) : WebSocketListener() {
    val result = CompletableDeferred<List<Session>>()
    private val page = SessionPage(node, machine)
    private val rows = mutableListOf<Session>()
    private val cursors = mutableSetOf<String>()
    private var id = 0

    private fun send(socket: WebSocket, method: String, params: JSONObject) {
        val message = JSONObject().put("jsonrpc", "2.0").put("id", ++id).put("method", method).put("params", params)
        if (!socket.send(message.toString())) fail()
    }

    override fun onOpen(webSocket: WebSocket, response: Response) {
        val capabilities = JSONObject().put("_meta", JSONObject().put("caudra/structuredOutput", 1))
        send(webSocket, "initialize", JSONObject().put("protocolVersion", 1).put("clientCapabilities", capabilities))
    }

    override fun onMessage(webSocket: WebSocket, text: String) {
        if (result.isCompleted) return
        try {
            val reply = JSONObject(text)
            if (reply.has("method") || reply.optInt("id", -1) != id) return
            val body = reply.getJSONObject("result")
            val params = JSONObject()
            if (id == 1) {
                if (body.getInt("protocolVersion") != 1) return fail()
                val features = body.optJSONObject("agentCapabilities")?.optJSONObject("_meta")?.optJSONObject("caudra")?.optJSONArray("features")
                page.canArrange = features != null && (0 until features.length()).any { features.opt(it) == "session/list/arrangement" }
                if (archived && !page.canArrange) return fail()
            } else {
                val sessions = body.getJSONArray("sessions")
                for (i in 0 until sessions.length()) page.parse(sessions.getJSONObject(i), archived)?.let(rows::add)
                val cursor = body.textField("nextCursor")
                if (cursor == null) {
                    result.complete(rows)
                    return
                }
                if (!cursors.add(cursor)) return fail()
                params.put("cursor", cursor)
            }
            if (archived) params.put("_meta", JSONObject().put("caudra", JSONObject().put("archived", true)))
            send(webSocket, "session/list", params)
        } catch (_: JSONException) {
            fail()
        }
    }

    private fun fail() {
        result.completeExceptionally(IOException(LIST_FAILED))
    }

    override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = fail()
    override fun onClosed(webSocket: WebSocket, code: Int, reason: String) = fail()
}

internal suspend fun ServerClient.listSessions(server: Server, node: String, machine: String, ticket: String, archived: Boolean = false): List<Session> {
    val listing = Listing(node, machine, archived)
    val socket = socket(server, "/api/acp?node=$node", listOf("caudra.acp", "caudra.ticket.$ticket"), listing)
    try {
        return withTimeoutOrNull(LIST_TIMEOUT_MS) { listing.result.await() } ?: throw IOException(LIST_FAILED)
    } finally {
        if (listing.result.isCompleted) socket.close(1000, null) else socket.cancel()
    }
}

private fun JSONObject.sessionNode(kind: String): String? {
    val id = textField("id") ?: return null
    if (!nodeId.matches(id) || opt("kind") != kind || opt("online") != true ||
        !isNull("revoked_at") || optBoolean("incompatible")) return null
    val scopes = optJSONArray("scopes") ?: return null
    return id.takeIf { (0 until scopes.length()).any { scopes.opt(it) == "sessions" } }
}

internal fun remoteMachines(nodes: JSONArray, forCreation: Boolean = false) = buildMap {
    for (i in 0 until nodes.length()) {
        val row = nodes.optJSONObject(i) ?: continue
        val id = row.sessionNode("remote") ?: continue
        if (forCreation) {
            val instances = row.optJSONArray("instances") ?: continue
            if ((0 until instances.length()).none { index ->
                    val policy = instances.optJSONObject(index)?.optJSONObject("policy")
                    policy?.opt("paused") == false && policy.opt("allow_new_sessions") == true
                }) continue
        }
        put(id, row.textField("label") ?: id)
    }
}.entries.toList()

internal suspend fun linkedSessions(
    discover: suspend () -> String,
    local: (String?) -> Unit = {},
    list: suspend (String, String) -> List<Session>,
): List<Session> {
    val results = mutableListOf<List<Session>>()
    withTimeoutOrNull(LINKED_BUDGET_MS) {
        val nodes = try {
            val directory = JSONArray(discover())
            local((0 until directory.length()).mapNotNull { directory.optJSONObject(it)?.sessionNode("local") }.singleOrNull())
            remoteMachines(directory)
        } catch (_: IOException) {
            return@withTimeoutOrNull
        } catch (_: JSONException) {
            return@withTimeoutOrNull
        }
        repeat(nodes.size) { results.add(emptyList()) }
        val next = AtomicInteger()
        repeat(minOf(nodes.size, LINKED_WORKERS)) {
            launch {
                while (true) {
                    val index = next.getAndIncrement()
                    val (node, label) = nodes.getOrNull(index) ?: break
                    results[index] = try {
                        list(node, label)
                    } catch (_: IOException) {
                        emptyList()
                    }
                }
            }
        }
    }
    return results.flatten()
}

internal class SessionStates {
    private data class Status(val label: String, val linked: Boolean)
    private val states = mutableMapOf<Pair<String, String>, Status>()

    @Synchronized fun clear() = states.clear()

    @Synchronized fun applyTo(rows: List<Session>, local: String? = null) = rows.map { row ->
        val host = local?.takeIf { row.node == SELF && states[it to row.id]?.linked == true }
        states[(host ?: row.node) to row.id]?.let { row.copy(status = it.label, host = host) } ?: row
    }

    private fun update(row: JSONObject, replace: Boolean = false): Boolean {
        val key = (row.textField("node") ?: SELF) to row.getString("session")
        val moved = replace && states.keys.removeAll { it.second == key.second && it.first != key.first }
        val state = row.opt("state")
        val status = when {
            row.optBoolean("offline") -> IDLE
            state is JSONObject && state.has("blocked") -> "waiting"
            state == "working" -> "working"
            state == "done" || state == "error" -> "finished"
            else -> IDLE
        }
        val linked = !row.optBoolean("offline") && row.optJSONObject("held_by")?.textField("node") == key.first
        if (status == IDLE && !linked) return states.remove(key) != null || moved
        val next = Status(status, linked)
        return states.put(key, next) != next || moved
    }

    @Synchronized fun accept(name: String, data: String): Boolean = try {
        when (name) {
            "snapshot" -> {
                val rows = JSONArray(data)
                states.clear()
                for (i in 0 until rows.length()) update(rows.getJSONObject(i))
                true
            }
            "status" -> update(JSONObject(data), replace = true)
            "sessions", "node", "nodes" -> true
            else -> false
        }
    } catch (_: JSONException) {
        throw IOException("Could not read a session update.")
    }
}

internal fun readEvents(source: BufferedSource, receive: (String, String) -> Unit): Boolean {
    var name = ""
    val data = StringBuilder()
    while (!source.exhausted()) {
        val line = source.readUtf8LineStrict(EVENT_LIMIT)
        when {
            line.isEmpty() -> {
                if (name == "renew") return true
                if (data.isNotEmpty()) receive(name, data.toString())
                name = ""
                data.setLength(0)
            }
            line.startsWith("event:") -> name = line.substringAfter(':').trim()
            line.startsWith("data:") -> {
                if (data.isNotEmpty()) data.append('\n')
                data.append(line.substringAfter(':').removePrefix(" "))
                if (data.length > EVENT_LIMIT) throw IOException("The server sent an oversized event.")
            }
        }
    }
    return false
}
