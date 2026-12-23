package ai.caudra.android.computers

import ai.caudra.android.chat.SELF_NODE
import ai.caudra.android.chat.text
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject

private const val GET = "GET"
private const val POST = "POST"
private const val NODES_PATH = "/api/nodes"
private const val INFO_PATH = "/api/info"
private const val PROTOCOL = 1
/** The hub holds a watch for up to 25 seconds before it answers. */
private const val WATCH_SECONDS = 60L
/** Starting a computer or updating Caudra in it can take the hub up to seven minutes. */
private const val CHANGE_SECONDS = 480L

/** Sends one request to the hub. `seconds` is how long its answer may take, null for the client's own limit. */
internal fun interface HubCall {
    suspend fun send(method: String, path: String, body: JSONObject?, seconds: Long?): String
}

/** The connected computer a turn starts in. */
internal data class SessionTarget(val host: String, val id: String, val enrollment: Long, val boot: Long) {
    val json get() = JSONObject().put("host", host).put("id", id).put("enrollment", enrollment).put("boot", boot)
}

internal data class TurnRequest(val key: ModelKey, val access: ToolAccess, val servers: Set<String>, val prompt: String)

/** The hub's routes for computers and for Caudra inside them. No call is ever sent twice. */
internal class ComputersApi(private val hub: HubCall, private val parsing: CoroutineDispatcher = Dispatchers.Default) {
    constructor(client: ServerClient, server: Server) : this(
        { method, path, body, seconds -> client.request(server, method, path, body, readSeconds = seconds) },
    )

    private suspend fun <T> read(path: String, parse: (String) -> T): T {
        val answer = hub.send(GET, path, null, null)
        return withContext(parsing) { parse(answer) }
    }

    suspend fun machines(): List<Machine> = read(NODES_PATH, ::parseMachines)

    /** The hub's own node ID, null on one that does not tell it. */
    suspend fun hubId(): String? = read(INFO_PATH) { JSONObject(it).text("node_id") }

    suspend fun list(node: String): List<Computer> = read(computersPath(node), ::parseComputers)

    suspend fun start(node: String, computer: Computer) = change(node, computer, "start")

    suspend fun stop(node: String, computer: Computer) = change(node, computer, "stop")

    private suspend fun change(node: String, computer: Computer, action: String): Computer =
        parseComputer(hub.send(POST, actionPath(node, computer, action), null, CHANGE_SECONDS))

    private suspend fun send(action: String, body: JSONObject = JSONObject(), seconds: Long? = null): String =
        hub.send(POST, "${computersPath()}/_node", body.put("protocol", PROTOCOL).put("action", action), seconds)

    private suspend fun nested(kind: String, action: String, body: JSONObject, seconds: Long? = null): String =
        send(kind, JSONObject().put("request", body.put("action", action)), seconds)

    private suspend fun remote(action: String, body: JSONObject, seconds: Long? = null) = nested("remote", action, body, seconds)

    suspend fun status(node: String, id: String): NodeStatus = parseStatus(
        if (node == SELF_NODE) send("status", JSONObject().put("id", id))
        else remote("status", JSONObject().put("host", node).put("id", id)),
    )

    /** `download` is the person's consent to fetch the published build on that machine. */
    suspend fun builds(node: String, download: Boolean): NodeBuilds = parseBuilds(
        send("builds", JSONObject().put("host", if (node == SELF_NODE) JSONObject.NULL else node).put("download", download)),
    )

    suspend fun models(): List<ModelChoice> = parseChoices(send("models"))

    /** The MCP servers set up in the computer. */
    suspend fun servers(target: SessionTarget): List<String> = parseServers(send("servers", JSONObject().put("target", target.json)))

    suspend fun enable(node: String, computer: Computer, build: Digest) {
        val seen = requireNotNull(computer.lifecycle)
        val body = JSONObject().put("id", computer.id).put("name", computer.name).put("archive_sha256", build.json)
        if (node == SELF_NODE) {
            send("enable", body.put("boot", seen.boot).put("revision", seen.revision), CHANGE_SECONDS)
            return
        }
        val review = JSONObject(remote("review", body.put("host", node))).getJSONObject("review")
        remote("enable", JSONObject().put("review", review), CHANGE_SECONDS)
    }

    /** Chooses `build` for the computer: at once in one that is up, else at its next start. */
    suspend fun update(node: String, computer: Computer, enrollment: Long, build: Digest) {
        val seen = requireNotNull(computer.lifecycle)
        val action = if (computer.up) "restart" else "stage"
        val body = JSONObject().put("id", computer.id).put("archive_sha256", build.json)
        if (node == SELF_NODE) {
            body.put("enrollment", enrollment)
            if (computer.up) body.put("boot", seen.boot).put("revision", seen.revision)
            send(action, body, CHANGE_SECONDS)
            return
        }
        val expected = JSONObject().put("enrollment", enrollment).put("boot", seen.boot).put("revision", seen.revision)
        remote(action, body.put("host", node).put("name", computer.name).put("expected", expected), CHANGE_SECONDS)
    }

    suspend fun disable(node: String, id: String, enrollment: Long) {
        val body = JSONObject().put("id", id).put("enrollment", enrollment)
        if (node == SELF_NODE) send("disable", body, CHANGE_SECONDS) else remote("disable", body.put("host", node), CHANGE_SECONDS)
    }

    suspend fun funding(host: String, id: String, enrollment: Long): Funding = parseFunding(
        nested("funding", "inspect", JSONObject().put("host", host).put("id", id).put("enrollment", enrollment)),
    )

    /** Allows what `access` says, or no model requests at all when null. */
    suspend fun allow(review: JSONObject, access: ModelAccess?): Funding {
        val body = JSONObject().put("review", review)
        return parseFunding(if (access == null) nested("funding", "disable", body) else nested("funding", "set", body.put("access", access.json)))
    }

    private suspend fun session(action: String, body: JSONObject, seconds: Long? = null): TurnView {
        val answer = nested("session", action, body, seconds)
        return withContext(parsing) { parseTurn(answer) }
    }

    private fun JSONObject.turn(turn: TurnRequest) =
        put("model", turn.key.model).put("account", turn.key.account).put("access", turn.access.wire).put("prompt", turn.prompt)
            .apply { if (turn.servers.isNotEmpty()) put("servers", JSONArray(turn.servers)) }

    suspend fun start(target: SessionTarget, directory: String, retention: Retention, turn: TurnRequest): TurnView = session(
        "start", JSONObject().put("target", target.json).put("directory", directory).put("retention", retention.wire).turn(turn),
    )

    suspend fun resume(target: SessionTarget, session: String, turn: TurnRequest): TurnView =
        session("continue", JSONObject().put("target", target.json).put("session", session).turn(turn))

    private fun named(host: String, id: String, session: String) =
        JSONObject().put("turn", JSONObject().put("host", host).put("id", id).put("session", session))

    /** The turn once it changed past revision `seen` or ended, with the events past `after`. Once another turn runs in
     * the session than the one that began at `started`, that one at once and from its start. */
    suspend fun watch(host: String, id: String, session: String, started: Long?, seen: Long, after: Long): TurnView = session(
        "watch", named(host, id, session).put("started_ms", started ?: JSONObject.NULL).put("seen", seen).put("after", after), WATCH_SECONDS,
    )

    suspend fun answer(host: String, id: String, session: String, ask: String, answer: Approval): TurnView =
        session("answer", named(host, id, session).put("approval", JSONObject().put("id", ask).put("answer", answer.wire)))

    suspend fun cancel(host: String, id: String, session: String): TurnView = session("cancel", named(host, id, session))

    suspend fun sessions(host: String, id: String, before: String?): SessionList = parseSessions(
        nested("archive", "list", JSONObject().put("host", host).put("id", id).put("before", before ?: JSONObject.NULL)),
    )

    private fun kept(host: String, id: String, entry: SessionEntry) =
        JSONObject().put("host", host).put("id", id).put("enrollment", entry.enrollment).put("session", entry.session)

    suspend fun transcript(host: String, id: String, entry: SessionEntry, after: Long): TranscriptPage {
        val answer = nested("archive", "read", kept(host, id, entry).put("after", after))
        return withContext(parsing) { parseTranscript(answer) }
    }

    /** Deletes the hub's copy. The computer keeps the session and stops sending it. */
    suspend fun deleteCopy(host: String, id: String, entry: SessionEntry) {
        nested("archive", "delete", kept(host, id, entry))
    }
}
