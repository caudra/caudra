package ai.caudra.android.workspace

import ai.caudra.android.chat.nodePrefix
import ai.caudra.android.chat.pathSegment
import ai.caudra.android.files.workbenchId
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerError
import java.io.IOException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

internal const val CARD_GONE = "This card is no longer on the board."
internal const val CARD_CHANGED = "This card changed. Refresh the board before deleting it."
internal const val UNLINKED = "The server did not confirm the card link."
private const val QUEUE_LIMIT = 20
private const val MAX_ISSUE_PAGES = 4
private const val INTEGRATIONS = "/api/integrations"
private const val UNREADABLE = "The server sent a reply this app cannot read."
private const val UNNAMED = "This does not name a checkout, card or issue."
private const val PARAGRAPH = "\n\n"
private val WORKING_LANES = setOf("inprogress", "doing", "wip")
private val REVIEW_LANES = setOf("review", "inreview", "codereview")
private val laneSeparators = Regex("[\\s\\p{Z}\\uFEFF_-]+")

internal data class QueueItem(
    val title: String, val detail: String, val card: Boolean, val key: String, val place: Place,
    val connection: String? = null, val repo: String? = null,
)

internal data class Handoff(val item: QueueItem, val text: String, val stamp: String) {
    fun unchanged(current: Handoff) = current.item == item && current.stamp == stamp && current.text == text
}

internal data class BoardLane(val id: String, val name: String, val done: Boolean)

internal data class BoardCard(
    val id: String, val lane: String, val title: String, val description: String, val revision: Long,
    val archived: Boolean, val sessions: List<String>, val labels: List<String>,
) {
    fun item(place: Place, laneName: String) = QueueItem(title, laneName, true, id, place)
}

internal class QueueBoard(val lanes: List<BoardLane>, val cards: List<BoardCard>) {
    private val byLane = cards.filterNot { it.archived }.groupBy { it.lane }
    fun inLane(id: String) = byLane[id].orEmpty()
    fun laneName(id: String) = lanes.firstOrNull { it.id == id }?.name.orEmpty()
}

private class Issue(val key: String, val title: String, val state: String, val done: Boolean, val url: String, val body: String)

private inline fun <T> reply(text: String, parse: (JSONObject) -> T): T = try {
    parse(JSONObject(text))
} catch (_: JSONException) {
    throw IOException(UNREADABLE)
}

private fun <T> JSONArray.rows(read: (JSONObject) -> T) = List(length()) { read(getJSONObject(it)) }

private fun JSONObject.nullableString(key: String): String? = when (val value = get(key)) {
    JSONObject.NULL -> null
    is String -> value
    else -> throw JSONException(key)
}

private fun parseCard(card: JSONObject) = BoardCard(
    card.getString("id"), card.getString("lane"), card.getString("title"), card.getString("description"),
    card.getLong("revision"), card.get("archivedAt") != JSONObject.NULL,
    card.getJSONArray("sessions").rows { it }.filter { it.optString("how") == "launched" }.map { it.getString("session") },
    card.getJSONArray("labels").let { labels -> List(labels.length()) { labels.getString(it) } },
)

internal class StaleCard(val latest: BoardCard) : IOException()

private fun parseBoard(value: JSONObject) = QueueBoard(
    value.getJSONArray("lanes").rows { BoardLane(it.getString("id"), it.getString("name"), it.getBoolean("done")) },
    value.getJSONArray("cards").rows(::parseCard),
).also { board ->
    val lanes = board.lanes.mapTo(mutableSetOf()) { it.id }
    if (lanes.isEmpty() || lanes.size != board.lanes.size || board.cards.any { it.lane !in lanes } ||
        board.cards.distinctBy { it.id }.size != board.cards.size) {
        throw IOException(UNREADABLE)
    }
}

private fun parseIssue(value: JSONObject) = Issue(
    value.getString("key"), value.getString("title"), value.getString("state"), value.getBoolean("done"),
    value.getString("url"), value.optString("body"),
)

private fun laneKey(name: String) = name.lowercase().replace(laneSeparators, "")

private fun workLanes(lanes: List<BoardLane>): Pair<BoardLane?, BoardLane?> {
    fun named(names: Set<String>) = lanes.firstOrNull { !it.done && laneKey(it.name) in names }
    val working = named(WORKING_LANES)
    val beforeDone = lanes.getOrNull(lanes.indexOfFirst(BoardLane::done) - 1)
    val fallback = beforeDone?.takeIf { working != null && lanes.indexOf(it) > lanes.indexOf(working) }
    return working to (named(REVIEW_LANES) ?: fallback)
}

private fun paragraphs(vararg parts: String) = parts.filter(String::isNotEmpty).joinToString(PARAGRAPH)

private fun launchDraft(card: BoardCard, lanes: List<BoardLane>): String {
    val (working, review) = workLanes(lanes)
    val steps = listOfNotNull(working?.let { "to \"${it.name}\" when you start" }, review?.let { "to \"${it.name}\" when you finish" })
    val moves = if (steps.isEmpty()) "" else ": move it ${steps.joinToString(" and ")}"
    val instruction = "Keep board card `${card.id}` current with the `board` module of the `code` tool$moves. Never move it to a done lane."
    return paragraphs(paragraphs(card.title.trim(), card.description.trim()), instruction)
}

private fun issueDraft(issue: Issue) = paragraphs("${issue.key}: ${issue.title.trim()}", issue.url, issue.body.trim())

private fun sameHost(left: String, right: String) =
    left.isNotBlank() && right.isNotBlank() && left.trim().lowercase() == right.trim().lowercase()

private fun issueConnection(catalog: JSONObject, host: String): String? {
    val forges = catalog.getJSONArray("integrations").rows { it }
        .filter { it.getJSONObject("capabilities").run { getBoolean("issues") && getBoolean("repositories") } }
        .map { it.getString("id") }.toSet()
    return catalog.getJSONArray("connections").rows { it }
        .firstOrNull { it.getString("integration") in forges && sameHost(it.getString("host"), host) }?.getString("id")
}

private fun named(value: String): String {
    if (value.isBlank() || value == "." || value == "..") throw IOException(UNNAMED)
    return value
}

private fun withQuery(path: String, query: List<Pair<String, String?>>) =
    path + "?" + query.mapNotNull { (key, value) -> value?.let { "$key=${pathSegment(it)}" } }.joinToString("&")

private fun worktreePath(node: String, worktree: String) = "${nodePrefix(named(node))}/worktrees/${pathSegment(named(worktree))}"

internal class QueueApi(private val send: suspend (method: String, path: String, body: JSONObject?) -> String) {
    constructor(client: ServerClient, server: Server) : this({ method, path, body -> client.request(server, method, path, body) })

    private suspend fun get(path: String) = send("GET", path, null)

    private fun path(place: Place) = "${worktreePath(place.node, place.workbenchId() ?: throw IOException(UNNAMED))}/board"

    private suspend fun snapshot(text: String) = withContext(Dispatchers.Default) { reply(text, ::parseBoard) }

    suspend fun board(place: Place) = snapshot(get(path(place)))

    private suspend fun change(place: Place, action: String, body: JSONObject) =
        snapshot(send("POST", "${path(place)}/card/$action", body))

    suspend fun save(place: Place, card: BoardCard?, lane: String, title: String, description: String, labels: List<String>): QueueBoard {
        require(title.isNotBlank())
        val body = JSONObject().put("title", title.trim()).put("description", description).put("labels", JSONArray(labels))
        if (card == null) return change(place, "create", body.put("lane", lane))
        return try {
            change(place, "update", body.put("card", card.id).put("revision", card.revision))
        } catch (error: ServerError) {
            if (error.status != 409) throw error
            val latest = try {
                parseCard(JSONObject(error.body).getJSONObject("current"))
            } catch (_: JSONException) {
                throw error
            }
            if (latest.id != card.id || latest.archived || latest.revision <= card.revision) throw error
            throw StaleCard(latest)
        }
    }

    suspend fun move(place: Place, card: BoardCard, lane: String, before: String? = null, after: String? = null): QueueBoard {
        require(before == null || after == null)
        val body = JSONObject().put("card", card.id).put("lane", lane)
        if (before != null || after != null) return change(place, "move", body.put("before", before).put("after", after))
        return change(place, "update", body.put("revision", card.revision))
    }

    suspend fun delete(place: Place, card: BoardCard): QueueBoard {
        val latest = board(place).cards.find { it.id == card.id }
        if (latest == null || latest.archived) throw IOException(CARD_GONE)
        if (latest.revision != card.revision) throw IOException(CARD_CHANGED)
        return change(place, "delete", JSONObject().put("card", card.id))
    }

    private suspend fun remote(place: Place): Remote? = place.remote ?: place.tree?.let { tree ->
        reply(get("${worktreePath(place.node, tree)}/git/status")) { status ->
            status.optJSONObject("remote")?.let { Remote(it.getString("host"), it.getString("path")) }
        }
    }

    suspend fun issues(place: Place): List<QueueItem>? {
        val remote = remote(place) ?: return null
        val connection = reply(get(INTEGRATIONS)) { issueConnection(it, remote.host) } ?: return null
        val found = linkedMapOf<String, Issue>()
        var cursor: String? = null
        var pages = 0
        do {
            val query = listOf("connection" to connection, "query" to "", "repo" to remote.path, "cursor" to cursor)
            val (items, next) = reply(get(withQuery("$INTEGRATIONS/issues", query))) {
                it.getJSONArray("items").rows(::parseIssue) to it.nullableString("next_cursor")
            }
            for (issue in items) if (!issue.done) found.putIfAbsent(issue.key, issue)
            cursor = next
            pages += 1
        } while (cursor != null && pages < MAX_ISSUE_PAGES && found.size < QUEUE_LIMIT)
        return found.values.take(QUEUE_LIMIT).map { QueueItem("${it.key}: ${it.title}", it.state, false, it.key, place, connection, remote.path) }
    }

    suspend fun read(item: QueueItem): Handoff {
        if (!item.card) {
            val connection = item.connection ?: throw IOException(UNNAMED)
            val path = withQuery("$INTEGRATIONS/issues/${pathSegment(named(item.key))}", listOf("connection" to connection, "repo" to item.repo))
            val issue = reply(get(path), ::parseIssue)
            if (issue.key != item.key || issue.done) throw IOException("This issue is no longer open or available.")
            val text = issueDraft(issue)
            return Handoff(item.copy(title = "${issue.key}: ${issue.title}", detail = issue.state), text, text)
        }
        val board = board(item.place)
        val card = board.cards.firstOrNull { it.id == item.key && !it.archived && board.lanes.any { lane -> lane.id == it.lane && !lane.done } }
            ?: throw IOException(CARD_GONE)
        val current = item.copy(title = card.title, detail = board.laneName(card.lane))
        return Handoff(current, launchDraft(card, board.lanes), "${card.revision}:${card.lane}")
    }

    suspend fun link(node: String, worktree: String, card: String, sessionId: String) {
        val body = JSONObject().put("card", card).put("session", sessionId).put("launched", true)
        val board = snapshot(send("POST", "${worktreePath(node, worktree)}/board/card/link", body))
        if (board.cards.none { it.id == card && sessionId in it.sessions }) throw IOException(UNLINKED)
    }
}
