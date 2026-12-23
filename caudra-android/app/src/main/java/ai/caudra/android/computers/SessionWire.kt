package ai.caudra.android.computers

import ai.caudra.android.chat.objects
import ai.caudra.android.chat.strings
import ai.caudra.android.chat.text
import org.json.JSONObject

/** What the tools of a turn may do. */
internal enum class ToolAccess(val wire: String) { ReadOnly("read_only"), Ask("ask") }
internal enum class Approval(val wire: String) { Allow("allow"), AllowTurn("allow_turn"), Deny("deny") }

internal enum class TurnEnd(val wire: String) {
    Finished("end_turn"), MaxTokens("max_tokens"), MaxTurns("max_turns"), Cancelled("cancelled"), Refusal("refusal"), Failed("failed"), Unknown("")
}

internal sealed interface TurnStatus {
    data object Running : TurnStatus
    data class Ended(val end: TurnEnd, val message: String? = null, val failure: String? = null, val reason: String? = null) : TurnStatus
    data class Refused(val reason: String) : TurnStatus
    data object FundingChanged : TurnStatus
    data object Interrupted : TurnStatus
    data object Unknown : TurnStatus
}

/** A tool call that waits for the owner. `cut` tells that `input` holds only its start. */
internal data class Ask(val id: String, val tool: String, val scopes: List<String>, val input: String, val cut: Boolean)

internal sealed interface TurnEvent {
    data class Said(val text: String) : TurnEvent
    data class ToolStarted(val id: String, val name: String) : TurnEvent
    data class ToolFinished(val id: String, val name: String, val failed: Boolean) : TurnEvent
    data object Compacting : TurnEvent
    data object Truncated : TurnEvent
}

/** A turn as the hub answers it. `next` counts the hub's own events, which may be more than `events` holds. */
/** `started` tells apart the turns of one session. */
internal data class TurnView(
    val session: String, val started: Long, val status: TurnStatus, val events: List<TurnEvent>, val next: Long, val revision: Long, val asks: List<Ask>,
)

/** A session whose copy the hub keeps. Its times are in seconds since 1970. */
internal data class SessionEntry(
    val enrollment: Long, val session: String, val title: String, val model: String, val updatedAt: Long, val turns: Long, val incomplete: Boolean,
)

internal data class SessionList(val sessions: List<SessionEntry>, val answering: List<String>)

internal sealed interface Content {
    data class User(val text: String) : Content
    data class Assistant(val text: String, val summary: Boolean) : Content
    data class Reasoning(val text: String) : Content
    data class ToolCall(val call: String, val name: String) : Content
    data class ToolResult(val call: String, val text: String, val failed: Boolean) : Content
    data object Unknown : Content
}

/** `partial` tells that part of it stayed in the computer. */
internal data class SessionItem(val id: String, val supersedes: String?, val partial: Boolean, val content: Content)

/** Another `revision` between two pages means the reader starts over. */
internal data class TranscriptPage(val incomplete: Boolean, val revision: Long, val items: List<SessionItem>, val next: Long?)

private fun view(text: String) = JSONObject(text).getJSONObject("view")

private fun status(row: JSONObject): TurnStatus = when (row.text("state")) {
    "running" -> TurnStatus.Running
    "ended" -> {
        val end = row.getJSONObject("end")
        val failure = row.optJSONObject("failure")
        TurnStatus.Ended(
            TurnEnd.entries.firstOrNull { it.wire == end.text("type") } ?: TurnEnd.Unknown,
            end.text("message"), failure?.text("kind"), failure?.text("reason"),
        )
    }
    "refused" -> TurnStatus.Refused(row.text("reason").orEmpty())
    "funding_changed" -> TurnStatus.FundingChanged
    "interrupted" -> TurnStatus.Interrupted
    else -> TurnStatus.Unknown
}

private fun event(row: JSONObject): TurnEvent? = when (row.text("type")) {
    "text" -> TurnEvent.Said(row.getString("text"))
    "tool_started" -> TurnEvent.ToolStarted(row.getString("id"), row.getString("name"))
    "tool_finished" -> TurnEvent.ToolFinished(row.getString("id"), row.getString("name"), row.optBoolean("failed"))
    "compacting" -> TurnEvent.Compacting
    "truncated" -> TurnEvent.Truncated
    else -> null
}

private fun ask(row: JSONObject) =
    Ask(row.getString("id"), row.getString("tool"), row.strings("scopes"), row.text("input").orEmpty(), row.optBoolean("cut"))

internal fun parseTurn(text: String): TurnView {
    val row = view(text)
    return TurnView(
        row.getJSONObject("turn").getString("session"), row.getLong("started_ms"), status(row.getJSONObject("status")),
        row.objects("events").mapNotNull(::event), row.getLong("next"), row.getLong("revision"), row.objects("asks").map(::ask),
    )
}

internal fun parseSessions(text: String): SessionList {
    val row = view(text)
    return SessionList(
        row.objects("sessions").map {
            SessionEntry(
                it.getLong("enrollment"), it.getString("session"), it.text("title").orEmpty(), it.text("model").orEmpty(),
                it.long("updated_at") ?: 0, it.long("turns") ?: 0, it.optBoolean("incomplete"),
            )
        },
        row.strings("answering"),
    )
}

private fun content(row: JSONObject): Content {
    fun body(name: String) = row.optJSONObject(name)
    body("user")?.let { return Content.User(it.getString("text")) }
    body("assistant")?.let { return Content.Assistant(it.getString("text"), it.optBoolean("summary")) }
    body("reasoning")?.let { return Content.Reasoning(it.getString("text")) }
    body("tool_call")?.let { return Content.ToolCall(it.getString("call_id"), it.getString("name")) }
    body("tool_result")?.let { return Content.ToolResult(it.getString("call_id"), it.getString("text"), it.optBoolean("is_error")) }
    return Content.Unknown
}

internal fun parseTranscript(text: String): TranscriptPage {
    val row = view(text)
    return TranscriptPage(
        row.optBoolean("incomplete"), row.getLong("revision"),
        row.objects("items").map { SessionItem(it.getString("id"), it.text("supersedes"), it.optBoolean("partial"), content(it.getJSONObject("content"))) },
        row.long("next"),
    )
}
