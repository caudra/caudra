package ai.caudra.android.network

import ai.caudra.android.TodoProgress
import java.io.IOException
import java.text.ParsePosition
import java.text.SimpleDateFormat
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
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
    val blocker: String? = null,
    val mode: String? = null,
    val progress: TodoProgress? = null,
    val waitingSince: Long? = null,
    val hasReply: Boolean = false,
    val unseen: Boolean = false,
    val shells: SessionShells? = null,
    val space: String? = null,
)

data class SessionShell(val callId: String, val subagent: String?, val task: String?)

data class SessionShells(val count: Int, val rows: List<SessionShell>)

/** `rows` is null while the hub's list can't be read. Without a `live` stream, the activity in them is the last this phone heard of. */
data class SessionFeed(val rows: List<Session>?, val live: Boolean, val revision: Long)

/** `silent` are the linked nodes that didn't answer, or null where the hub didn't say which it has. */
internal data class SessionListing(val rows: List<Session>, val local: String? = null, val online: Boolean = true, val silent: Set<String>? = emptySet())

internal class LinkedSessions(val rows: List<Session>, val silent: Set<String>?)

/** The status of a row this phone saved, whose session may be doing anything by now. */
internal const val SAVED = "saved"
private const val SELF = "self"
private const val IDLE = "idle"
private const val UNAVAILABLE = "unavailable"
private const val LIST_FAILED = "Could not read the session list."
private const val LIST_COALESCE_MS = 100L
private const val FIRST_RETRY_MS = 500L
private const val LIST_RETRY_MS = 5_000L

/** The longest wait before linked machines that did not answer are asked again. No event tells when one is back. */
private const val SILENT_RETRY_MS = 60_000L
private const val EVENT_LIMIT = 4L * 1024 * 1024
private const val LIST_TIMEOUT_MS = 30_000L
private const val LINKED_BUDGET_MS = 2_000L
private const val LINKED_WORKERS = 3
private const val MAX_RUNNING_SHELLS = 8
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
        val reply = meta?.textField("lastReply")
        val preview = reply ?: prompt.orEmpty()
        val cwd = row.textField("cwd").orEmpty()
        val project = cwd.trimEnd('/', '\\').substringAfterLast('/').substringAfterLast('\\')
        return Session(id, node, title, project, preview.replace(whitespace, " ").trim(), IDLE,
            millis(row.optString("updatedAt")), machine, cwd, meta?.opt("pinned") == true,
            (meta?.opt("pinOrder") as? Number)?.toLong(), canArrange, hasReply = reply != null, space = meta?.textField("space"))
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
    val online = opt("online") as? Boolean ?: return null
    if (!nodeId.matches(id) || opt("kind") != kind || (!online && kind != "local") ||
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
    local: (String?, Boolean) -> Unit = { _, _ -> },
    list: suspend (String, String) -> List<Session>,
): LinkedSessions {
    var nodes = emptyList<Map.Entry<String, String>>()
    val results = ConcurrentHashMap<String, List<Session>>()
    var known = false
    withTimeoutOrNull(LINKED_BUDGET_MS) {
        nodes = try {
            val directory = JSONArray(discover())
            val terminal = (0 until directory.length()).mapNotNull { directory.optJSONObject(it) }
                .singleOrNull { it.sessionNode("local") != null }
            local(terminal?.textField("id"), terminal?.opt("online") == true)
            remoteMachines(directory)
        } catch (_: IOException) {
            return@withTimeoutOrNull
        } catch (_: JSONException) {
            return@withTimeoutOrNull
        }
        known = true
        val next = AtomicInteger()
        repeat(minOf(nodes.size, LINKED_WORKERS)) {
            launch {
                while (true) {
                    val index = next.getAndIncrement()
                    val (node, label) = nodes.getOrNull(index) ?: break
                    try {
                        results[node] = list(node, label)
                    } catch (_: IOException) {
                        continue
                    }
                }
            }
        }
    }
    val silent = nodes.map { it.key }.filterNot(results::containsKey).toSet()
    return LinkedSessions(nodes.flatMap { results[it.key].orEmpty() }, silent.takeIf { known })
}

private data class Holder(val kind: String?, val instance: String?, val tenure: Long?)

private data class Status(
    val order: Long,
    val holder: Holder?,
    val saved: Boolean,
    val label: String,
    val blocker: String?,
    val waitingSince: Long?,
    val mode: String?,
    val progress: TodoProgress?,
    val shells: SessionShells?,
    val space: String?,
    /** The session is open nowhere. No status follows when it changes, so its row stays as listed. */
    val closed: Boolean,
)

private fun shellsOf(row: JSONObject): SessionShells? {
    val count = (row.opt("shells") as? Int)?.takeIf { it >= 0 } ?: return null
    if (count == 0) return SessionShells(0, emptyList())
    val listed = row.optJSONArray("running_shells") ?: JSONArray()
    val rows = (0 until minOf(listed.length(), MAX_RUNNING_SHELLS)).mapNotNull { index ->
        val shell = listed.optJSONObject(index) ?: return@mapNotNull null
        val agent = if (shell.isNull("subagent")) null else shell.textField("subagent") ?: return@mapNotNull null
        SessionShell(shell.textField("call_id") ?: return@mapNotNull null, agent, shell.textField("task"))
    }
    return SessionShells(maxOf(count, rows.size), rows)
}

private fun Session.atRest() = unavailable().copy(status = IDLE, host = null)

private fun Session.withActivityOf(other: Session) = copy(status = other.status, host = other.host, blocker = other.blocker,
    waitingSince = other.waitingSince, mode = other.mode, progress = other.progress, shells = other.shells)

/** [before] are the rows on screen when the hub was last heard of. They stand in for what it hasn't told yet. */
internal class SessionStates(before: List<Session> = emptyList(), private val now: () -> Long = System::currentTimeMillis) {
    private var states = mutableMapOf<Pair<String, String>, Status>()
    private val requests = MutableStateFlow(0L)
    private val changes = Channel<Unit>(Channel.CONFLATED)
    private var order = 0L
    private var revision = 0L
    private var heard = before.associateBy { it.node to it.id }
    private var listing = before.takeIf { it.isNotEmpty() }?.let { rows -> SessionListing(rows.map { it.atRest() }) }
    private var known = heard.keys
    private var failed = false
    private var connected = false
    private var listed = false
    private val live get() = connected && listed

    @Synchronized fun applyTo(rows: List<Session>, local: String? = null, online: Boolean = true) = rows.map { row ->
        val direct = states[row.node to row.id]
        val terminal = if (row.node == SELF && local != null) states[local to row.id] else null
        val state = if (terminal != null && terminal.order > (direct?.order ?: 0)) terminal else direct
        when {
            state == null -> heard[row.node to row.id]?.let(row::withActivityOf) ?: row
            state.closed -> row
            state === terminal && (state.holder == null || !online) -> row.copy(status = UNAVAILABLE)
            else -> row.copy(status = state.label, host = local.takeIf { state === terminal }, blocker = state.blocker,
                waitingSince = state.waitingSince, mode = state.mode, progress = state.progress, shells = state.shells, space = state.space)
        }
    }

    private fun update(row: JSONObject, snapshot: MutableMap<Pair<String, String>, Status>? = null) {
        val node = if (!row.has("node")) SELF else row.textField("node") ?: throw JSONException("node")
        if (node != SELF && !nodeId.matches(node)) throw JSONException("node")
        val key = node to (row.textField("session") ?: throw JSONException("session"))
        val before = states[key]
        val held = row.optJSONObject("held_by")
        val linked = node != SELF && held != null && held.textField("node") == node
        val holder = when {
            linked -> Holder(held.textField("kind"), held.textField("instance"), (held.opt("tenure") as? Number)?.toLong())
            node == SELF && row.textField("holder") == "terminal" -> Holder("terminal", null, null)
            else -> null
        }
        val unavailable = row.optBoolean("offline") || (!row.isNull("held_by") && !linked)
        val state = row.opt("state")
        val blocker = if (!unavailable && state is JSONObject && state.has("blocked")) {
            when (val kind = state.textField("blocked")) {
                "permission", "question", "auth", "secret", "plan", "provider" -> kind
                else -> "unknown"
            }
        } else null
        val label = when {
            unavailable -> UNAVAILABLE
            blocker != null -> "waiting"
            state == "working" -> "working"
            state == "error" -> "failed"
            state == "done" -> "finished"
            else -> IDLE
        }
        val since = blocker?.let { before?.takeIf { it.blocker == blocker && it.holder == holder }?.waitingSince ?: now() }
        val mode = if (unavailable) null else row.textField("mode")?.takeIf { it == "build" || it == "plan" }
        val progress = if (unavailable) null else TodoProgress.fromSummary(row.optJSONObject("todos"))
        val shells = if (unavailable) null else shellsOf(row)
        val saved = row.opt("saved") == true
        val closed = row.opt("holder") === JSONObject.NULL
        (snapshot ?: states)[key] = Status(++order, holder, saved, label, blocker, since, mode, progress, shells, row.textField("space"), closed)
        if (snapshot != null) return
        val local = listing?.local
        val alias = when (node) {
            SELF -> local
            local -> SELF
            else -> null
        }
        val aliasKey = alias?.let { it to key.second }
        val moved = aliasKey != null && states.remove(aliasKey) != null
        val unknown = before == null && key !in known && aliasKey !in known
        if (moved || unknown || before?.holder != holder || (before?.label == UNAVAILABLE) != unavailable ||
            (before != null && before.saved != saved)) requests.value++
    }

    @Synchronized fun accept(name: String, data: String): Boolean {
        try {
            when (name) {
                "snapshot" -> {
                    val rows = JSONArray(data)
                    val snapshot = mutableMapOf<Pair<String, String>, Status>()
                    for (i in 0 until rows.length()) update(rows.getJSONObject(i), snapshot)
                    states = snapshot
                    connected = true
                    if (listed) heard = emptyMap()
                    relist()
                }
                "status" -> if (connected) update(JSONObject(data)) else return false
                "sessions", "node", "nodes", "spaces" -> relist()
                else -> return false
            }
        } catch (_: JSONException) {
            throw IOException("Could not read a session update.")
        }
        changes.trySend(Unit)
        return true
    }

    @Synchronized fun disconnected() {
        if (!connected) return
        connected = false
        listed = false
        changes.trySend(Unit)
    }

    /** Reads the list once more, and answers whether the hub is being heard. */
    @Synchronized fun relist(): Boolean {
        requests.value++
        return live
    }

    private fun show(page: SessionListing) {
        listing = page
        known = page.rows.mapTo(mutableSetOf()) { it.node to it.id }
        failed = false
        changes.trySend(Unit)
    }

    private fun linked(from: (String) -> Boolean) = listing?.rows.orEmpty().filter { it.node != SELF && from(it.node) }

    @Synchronized private fun hub(rows: List<Session>) {
        show(SessionListing(rows + linked { true }, listing?.local, listing?.online ?: true))
    }

    @Synchronized private fun listed(result: SessionListing?) {
        if (result == null) {
            failed = true
            changes.trySend(Unit)
            return
        }
        listed = true
        revision++
        if (connected) heard = emptyMap()
        show(result.copy(rows = result.rows + linked { result.silent == null || it in result.silent }))
    }

    @Synchronized private fun feed(): SessionFeed? {
        if (failed) return SessionFeed(null, false, revision)
        return listing?.let { SessionFeed(applyTo(it.rows, it.local, it.online), live, revision) }
    }

    /** `list` may hand the hub's own sessions over first, while linked nodes still have to answer. */
    suspend fun watch(list: suspend (hub: (List<Session>) -> Unit) -> SessionListing, publish: (SessionFeed) -> Unit) = coroutineScope {
        launch {
            var retry = FIRST_RETRY_MS
            while (true) {
                val request = requests.value
                val result = try { list(::hub) } catch (_: IOException) { null }
                listed(result)
                if (result == null) {
                    delay(retry.coerceAtMost(LIST_RETRY_MS))
                    retry = (retry * 2).coerceAtMost(SILENT_RETRY_MS)
                    continue
                }
                if (result.silent?.isEmpty() == true) {
                    retry = FIRST_RETRY_MS
                    requests.first { it != request }
                } else {
                    withTimeoutOrNull(retry) { requests.first { it != request } }
                    retry = (retry * 2).coerceAtMost(SILENT_RETRY_MS)
                }
                delay(LIST_COALESCE_MS)
            }
        }
        for (change in changes) feed()?.let(publish)
    }
}

internal fun Session.unavailable() = copy(status = UNAVAILABLE, blocker = null, waitingSince = null, mode = null, progress = null, shells = null)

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
