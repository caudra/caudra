package ai.caudra.android.inbox

import java.text.DateFormat
import java.util.Date
import org.json.JSONObject

internal const val MISSING_REVIEW = "The server did not return enough information to review this item."

internal data class Fact(val label: String, val value: String)

internal enum class Action(val label: String, val prompt: String, val input: String? = null) {
    Release("Release", "Queue this message for the recipient?"),
    RejectMail("Reject", "Reject this message without delivering it?"),
    Retry("Retry", "Return this work to the group for another attempt?"),
    CancelWork("Cancel work", "Stop the group from retrying this work?"),
    Approve("Approve", "Let the assignee decide whether to accept this request?"),
    Reject("Reject", "Reject this request?", "Reason for the requester"),
    Cancel("Cancel commission", "Cancel this commission?", "Reason for the requester"),
    Guide("Send guidance", "Guide the assignee", "Guidance"),
    Dismiss("Dismiss", "Remove this commission from the inbox?"),
}

internal data class Request(val path: String, val body: JSONObject?)

internal class Review(
    val title: String,
    val facts: List<Fact>,
    val warning: String? = null,
    val actions: List<Action> = emptyList(),
    private val request: ((Action, String, Boolean) -> Request)? = null,
    private val commission: String? = null,
) {
    fun decision(action: Action, reason: String = "", interrupt: Boolean = false): Request {
        require(action in actions && (action.input == null || reason.isNotBlank()))
        return requireNotNull(request)(action, reason.trim(), interrupt)
    }

    fun confirm(action: Action, reply: String): String {
        require(action in actions)
        val data by lazy { JSONObject(reply) }
        if (commission != null && action != Action.Dismiss) {
            val updated = if (action == Action.Guide) data.getJSONObject("commission") else data
            require(updated.text("id") == commission)
        }
        return when (action) {
            Action.Release -> "Message queued.".also { require(data.text("result") == "queued") }
            Action.RejectMail -> "Message rejected.".also { require(data.text("result") == "rejected") }
            Action.Retry -> "Work queued for retry.".also { require(data.text("state") == "pending") }
            Action.CancelWork -> "Work cancelled.".also { require(data.text("state") == "cancelled") }
            Action.Approve -> "Commission approved.".also { require(data.text("approval") == "approved") }
            Action.Reject -> "Commission rejected.".also { require(data.text("approval") == "rejected") }
            Action.Cancel -> "Commission cancelled.".also { require(data.text("state") == "cancelled") }
            Action.Guide -> {
                require(data.getJSONObject("note").text("kind") == "guidance")
                if (data.optBoolean("downgraded")) "Guidance sent without interrupting the assignee." else "Guidance sent."
            }
            Action.Dismiss -> "Commission dismissed."
        }
    }
}

private fun JSONObject.required(key: String) = requireNotNull(text(key))

private fun JSONObject.strings(key: String): List<String> {
    if (!has(key)) return emptyList()
    val values = getJSONArray(key)
    return List(values.length()) { values.get(it) as String }
}

internal fun heldReview(target: Target.Held, data: JSONObject): Review {
    val revision = data.required("revision")
    val token = requireNotNull(data.number("token"))
    val summary = data.getJSONObject("summary")
    val blocker = summary.text("approval_blocker")
    val facts = buildList {
        val external = summary.get("external") as Boolean
        val source = when {
            summary.text("ingress_token") != null -> "Webhook"
            external -> "External script"
            else -> "Agent"
        }
        add(Fact("From", listOfNotNull(summary.required("sender_name"), source, summary.text("sender_machine")).joinToString(" · ")))
        target.thread?.let { add(Fact("Thread", it)) }
        add(Fact("Held because", summary.required("reason")))
        if (summary.has("screening")) {
            val screening = summary.getJSONObject("screening")
            val verdict = when (screening.required("kind")) {
                "not_screened" -> "Not screened"
                "flagged" -> "Flagged by screening"
                "would_flag" -> "Screening would flag this message"
                "incomplete" -> "Screening incomplete"
                else -> throw IllegalArgumentException()
            }
            add(Fact("Screening", (listOf(verdict) + screening.strings("details")).joinToString("\n")))
        }
        add(Fact("Message", data.required("text")))
    }
    val actions = if (blocker == null) listOf(Action.Release, Action.RejectMail) else listOf(Action.RejectMail)
    return Review("To ${target.recipient}", facts, blocker, actions, request = { action, _, _ ->
        val decision = if (action == Action.Release) "approve" else "reject"
        Request("$INBOX/${target.row}/decision", JSONObject().put("decision", decision).put("token", token).put("revision", revision))
    })
}

internal fun commissionReview(target: Target.Commission, data: JSONObject): Review {
    require(data.required("id") == target.id)
    val state = data.required("state")
    val approval = data.required("approval")
    val revision = data.number("revision")
    val text = data.text("text")
    val facts = buildList {
        add(Fact("Status", data.status()))
        add(Fact("Request", text ?: "The server no longer has the request text."))
        data.number("deadline_ms")?.let { add(Fact("Deadline", DateFormat.getDateTimeInstance().format(Date(it)))) }
        data.text("reason")?.let { add(Fact("Reason", it)) }
        data.text("result")?.let { add(Fact("Result", it)) }
        for (evidence in data.strings("evidence")) add(Fact("Evidence", evidence))
        data.text("progress")?.let { add(Fact("Progress", it)) }
        if (data.has("notes")) {
            val notes = data.getJSONArray("notes")
            for (index in 0 until notes.length()) {
                val note = notes.getJSONObject(index)
                add(Fact(note.required("kind").replaceFirstChar(Char::uppercase), note.required("body")))
            }
        }
    }
    val validApproval = when (state) {
        "requested" -> approval in listOf("none", "approved", "pending")
        "accepted", "in_progress" -> approval == "none" || approval == "approved"
        "completed", "failed", "declined", "cancelled" -> approval in listOf("none", "approved", "pending", "rejected")
        else -> false
    }
    if (revision == null || revision !in 1..UInt.MAX_VALUE.toLong() || text == null ||
        data.text("requester") == null || data.text("assignee") == null || !validApproval) {
        return Review(data.parties(), facts, MISSING_REVIEW)
    }
    val actions = buildList {
        if (state == "requested" && approval == "pending") addAll(listOf(Action.Approve, Action.Reject))
        if (state == "accepted" || state == "in_progress") add(Action.Guide)
        if (state in listOf("requested", "accepted", "in_progress")) add(Action.Cancel)
        if (target.dismissible && state in listOf("failed", "declined")) add(Action.Dismiss)
    }
    return Review(data.parties(), facts, actions = actions, commission = target.id, request = { action, input, interrupt ->
        val body = JSONObject().put("revision", revision)
        val payload = when (action) {
            Action.Guide -> body.put("text", input).apply { if (interrupt) put("interrupt", true) }
            Action.Reject, Action.Cancel -> body.put("reason", input)
            Action.Dismiss -> null
            else -> body
        }
        Request("$COMMISSIONS/${encode(target.id)}/${action.name.lowercase()}", payload)
    })
}

private fun JSONObject.matches(target: Target.Work) =
    text("name") == target.name && text("group") == target.group && text("state") == "paused"

internal fun workSequence(target: Target.Work, detail: JSONObject): Long {
    val item = detail.getJSONObject("item")
    require(item.matches(target) && item.number("changed") == target.revision)
    return requireNotNull(item.number("seq"))
}

internal fun workReview(target: Target.Work, detail: JSONObject, trace: JSONObject): Review {
    val item = detail.getJSONObject("item")
    val message = trace.getJSONObject("message")
    val topic = item.required("topic")
    require(message.number("seq") == workSequence(target, detail) && message.text("topic") == topic)
    val work = trace.getJSONArray("work")
    require((0 until work.length()).any { work.getJSONObject(it).matches(target) })
    val facts = buildList {
        add(Fact("Work item", target.name))
        add(Fact("Topic", topic))
        add(Fact("From", message.required("sender")))
        detail.text("reason")?.let { add(Fact("Paused because", it)) }
        add(Fact("Message", trace.required("text")))
        detail.text("result")?.let { add(Fact("Result", it)) }
        val attempts = detail.getJSONArray("attempts")
        for (index in 0 until attempts.length()) {
            val attempt = attempts.getJSONObject(index)
            val outcome = listOfNotNull(attempt.text("outcome"), attempt.text("detail")).joinToString("\n")
            add(Fact("Attempt ${attempt.getInt("attempt")}", outcome.ifBlank { "No result yet" }))
        }
    }
    return Review("Group ${target.group}", facts, actions = listOf(Action.Retry, Action.CancelWork), request = { action, _, _ ->
        val choice = if (action == Action.Retry) "retry" else "cancel"
        Request("$INBOX/work/${encode(target.name)}", JSONObject().put("action", choice).put("revision", target.revision))
    })
}
