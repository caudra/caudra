package ai.caudra.android.inbox

import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerError
import ai.caudra.android.network.nodeId
import java.io.IOException
import java.net.URLEncoder
import org.json.JSONException
import org.json.JSONObject

internal const val INBOX = "/api/inbox"
internal const val COMMISSIONS = "/api/commissions"

internal enum class Queue(val title: String, val path: String) {
    Inbox("Inbox", INBOX), Commissions("All commissions", COMMISSIONS),
}

internal enum class Kind(val title: String) {
    APPROVAL("Waiting for you"), BUDGET("Spent budgets"), COMMISSION("Commissions to approve"), COMMISSION_FAILED("Failed commissions"),
    WORK_REVIEW("Paused group work"), HELD("Held for review"), QUEUE_PROBLEM("Not delivered yet"),
    EXPIRED("Expired"), DEAD_LETTERED("Undeliverable"), HISTORY("All commissions"), OTHER("Other"),
}

internal sealed interface Target {
    data class Held(val row: Long, val recipient: String, val thread: String?) : Target
    data class Commission(val id: String, val dismissible: Boolean) : Target
    data class Work(val name: String, val group: String, val revision: Long) : Target
}

internal data class Approval(val node: String, val session: String, val blocker: String) {
    fun onHub(ownNode: String?) = if (node == ownNode && nodeId.matches(node)) copy(node = "self") else this
}

/** The spent budget of `space`. `later` is the answer that lets its work wait until the budget starts over. */
internal data class SpentBudget(val space: String, val later: String) {
    val path get() = "$INBOX/budget/${encode(space)}/later"
}

internal data class Entry(
    val kind: Kind,
    val title: String,
    val subtitle: String?,
    val preview: String?,
    val created: Long?,
    val target: Target?,
    val info: List<Fact> = emptyList(),
    val approval: Approval? = null,
    val budget: SpentBudget? = null,
)

internal data class Page(
    val entries: List<Entry>,
    val next: String?,
    val more: Map<Kind, Int>,
    val paused: Boolean,
)

internal fun JSONObject.text(key: String) = (opt(key) as? String)?.takeIf(String::isNotBlank)

internal fun JSONObject.number(key: String): Long? = when (val value = opt(key)) {
    is Long -> value
    is Int -> value.toLong()
    else -> null
}?.takeIf { it >= 0 }

internal fun JSONObject.agent(key: String, alias: String = "${key}_alias"): String? =
    text(alias)?.let { "@$it" } ?: text(key)

internal fun JSONObject.parties() = "${agent("requester") ?: "Unknown requester"} → ${agent("assignee") ?: "Unknown assignee"}"

internal fun JSONObject.status(): String = if (text("state") == "requested" && text("approval") == "pending") {
    "Needs approval"
} else text("state")?.replace('_', ' ')?.replaceFirstChar(Char::uppercase) ?: "Unknown status"

private fun JSONObject.commission(kind: Kind) = Entry(
    kind, parties(), status(), text("text") ?: text("reason") ?: text("result"), number("created_ms"),
    text("id")?.let { Target.Commission(it, kind == Kind.COMMISSION_FAILED) },
)

private fun JSONObject.spentBudget(): Entry {
    val budget = optJSONObject("budget")
    val space = budget?.text("space")
    val later = when (budget?.text("per")) {
        "day" -> "Continue tomorrow"
        "week" -> "Continue next week"
        "month" -> "Continue next month"
        else -> null
    }
    return Entry(Kind.BUDGET, budget?.text("name") ?: "Unknown space", null, text("reason"), null, null,
        budget = if (space != null && later != null) SpentBudget(space, later) else null)
}

private fun JSONObject.entry(): Entry {
    val kind = Kind.entries.find { it.name.lowercase() == text("kind") } ?: Kind.OTHER
    if (kind == Kind.BUDGET) return spentBudget()
    if (kind == Kind.COMMISSION || kind == Kind.COMMISSION_FAILED) {
        optJSONObject("commission")?.let { return it.commission(kind) }
    }
    val sender = optJSONObject("sender")
    val from = sender?.text("sender_name")?.let { name ->
        val handle = sender.text("sender_handle")?.let { " (@$it)" }.orEmpty()
        "From $name$handle"
    }
    val recipient = agent("agent", "alias")
    val work = optJSONObject("work")
    val row = number("row")
    val title = if (kind == Kind.WORK_REVIEW) work?.text("group")?.let { "Group $it" } else recipient
    val target = when (kind) {
        Kind.HELD -> if (row != null && row > 0 && recipient != null) {
            Target.Held(row, recipient, sender?.text("thread_topic"))
        } else null
        Kind.WORK_REVIEW -> work?.run {
            val name = text("name") ?: return@run null
            val group = text("group") ?: return@run null
            Target.Work(name, group, number("revision") ?: return@run null)
        }
        else -> null
    }
    val subtitle = if (kind == Kind.APPROVAL) when (text("block")) {
        "permission" -> "Permission requested"
        "question" -> "Waiting for an answer"
        "auth" -> "Sign-in required"
        "plan" -> "Plan ready for review"
        "secret" -> "Waiting for a secret"
        "provider" -> "Model provider not answering"
        else -> "Waiting for you"
    } else from
    val preview = if (kind == Kind.HELD) null else sender?.text("text")
    val approval = if (kind == Kind.APPROVAL) text("node")?.let { node ->
        text("session")?.let { session -> text("block")?.let { Approval(node, session, it) } }
    } else null
    return Entry(kind, title ?: "Unknown recipient", subtitle, text("reason") ?: preview, number("created_ms"), target, buildList {
        subtitle?.let { add(Fact("Status", it)) }
        text("reason")?.let { add(Fact("Reason", it)) }
        preview?.let { add(Fact("Message preview", it)) }
        number("attempts")?.takeIf { it > 0 }?.let { add(Fact("Attempts", it.toString())) }
        text("node")?.let { add(Fact("Machine", it)) }
        text("session")?.let { add(Fact("Session", it)) }
    }, approval)
}

internal fun parsePage(queue: Queue, data: JSONObject): Page {
    val rows = data.getJSONArray("items")
    val entries = List(rows.length()) { index ->
        val row = rows.getJSONObject(index)
        if (queue == Queue.Inbox) row.entry() else row.commission(Kind.HISTORY)
    }
    val next = if (queue == Queue.Inbox) data.number("next")?.toString() else data.text("next")
    val more = data.optJSONObject("more")
    return Page(entries, next, Kind.entries.associateWith { more?.optInt(it.name.lowercase()) ?: 0 }, data.optBoolean("paused"))
}

internal fun encode(value: String): String {
    require(value.isNotBlank() && value != "." && value != "..")
    return URLEncoder.encode(value, "UTF-8").replace("+", "%20")
}

internal class InboxApi(private val client: ServerClient, private val server: Server) {
    private suspend fun get(path: String) = JSONObject(client.request(server, "GET", path))

    suspend fun list(queue: Queue, previous: Page?): Page {
        val suffix = previous?.next?.let { "?before=${encode(it)}" }.orEmpty()
        val parsed = parsePage(queue, get(queue.path + suffix))
        val page = if (parsed.entries.none { it.approval != null }) parsed else {
            val ownNode = try {
                get("/api/info").text("node_id")
            } catch (_: IOException) {
                null
            } catch (_: JSONException) {
                null
            }
            parsed.copy(entries = parsed.entries.map { it.copy(approval = it.approval?.onHub(ownNode)) })
        }
        return previous?.copy(entries = previous.entries + page.entries, next = page.next) ?: page
    }

    suspend fun open(entry: Entry): Review = when (val target = entry.target) {
        is Target.Held -> heldReview(target, get("$INBOX/${target.row}/review"))
        is Target.Commission -> commissionReview(target, get("$COMMISSIONS/${encode(target.id)}"))
        is Target.Work -> {
            val detail = get("/api/messaging/work/${encode(target.name)}")
            val seq = workSequence(target, detail)
            workReview(target, detail, get("/api/messaging/activity/$seq"))
        }
        null -> Review(entry.title, entry.info, warning = when (entry.kind) {
            Kind.APPROVAL, Kind.QUEUE_PROBLEM, Kind.EXPIRED, Kind.DEAD_LETTERED -> null
            else -> MISSING_REVIEW
        })
    }

    suspend fun decide(review: Review, action: Action, reason: String, interrupt: Boolean): String {
        val request = review.decision(action, reason, interrupt)
        val reply = client.request(server, "POST", request.path, request.body)
        return review.confirm(action, reply)
    }

    suspend fun putOff(budget: SpentBudget) {
        client.request(server, "POST", budget.path)
    }
}

internal fun Exception.failure(listing: Boolean = false): String {
    if (this !is ServerError) return when (this) {
        is IOException -> "Could not reach the server. Check your connection and try again."
        else -> if (listing) "Could not read the inbox." else MISSING_REVIEW
    }
    if (listing && status in listOf(404, 503)) return "The inbox is unavailable on this server."
    val reason = runCatching { JSONObject(body).text("reason") }.getOrNull()
    return when (reason) {
        "stale_review", "revision_conflict", "wrong_state", "work_changed" -> "This item changed. Refresh the inbox and review it again."
        "commission_not_found", "inbox_item_not_found", "message_not_found" -> "This item is no longer available."
        "holder_unreachable" -> "The machine holding this message is offline. Try again when it reconnects."
        "decision_refused" -> "The recipient's message policy refused this decision."
        "too_large" -> "Guidance can be up to 4 KiB."
        else -> message ?: "The server refused the request."
    }
}
