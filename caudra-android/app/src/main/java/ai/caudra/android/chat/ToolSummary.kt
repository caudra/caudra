package ai.caudra.android.chat

import java.util.Locale
import org.json.JSONException
import org.json.JSONObject

private const val UNNAMED_TITLE = "Tool call"
private const val SEPARATOR = " · "
private const val MILLIS_PER_SECOND = 1000.0
private const val TENTH_SECOND_MS = 100
private const val SHORT_SECONDS = 10
private const val SECONDS_PER_MINUTE = 60
private const val DRAFTING = "drafting"
private const val AWAITING_APPROVAL = "awaitingApproval"
private val ESTIMATE = Regex("""^~[\d.,]+[kmb]? tokens?$""")
private val NAME_PARTS = Regex("""[_.\-\s]+""")
private val TARGET_ARGUMENTS = listOf("symbol", "task", "filePath", "pattern", "query", "url", "path", "command")
private val OUTCOMES = mapOf(
    "cancelled" to "Cancelled",
    "timeout" to "Timed out",
    "denied" to "Denied",
    "not_found" to "Not found",
    "invalid_input" to "Invalid input",
)

internal enum class ToolTone { Busy, Done, Warning, Failed }

internal data class ToolSummary(
    val verb: String?,
    val target: String,
    val state: String,
    val detail: String?,
    val tone: ToolTone,
    val added: Int?,
    val removed: Int?,
)

internal val ToolCall.expandable: Boolean get() = body != null || output != null || deferred != null || script != null

internal fun ToolCall.opensByDefault(): Boolean = when {
    status == ToolStatus.Failed -> true
    hints?.collapsed == true -> false
    body is ToolBody.Todos || body is ToolBody.Changes || body is ToolBody.Calls -> true
    else -> status == ToolStatus.Running && hints?.window == true
}

internal fun ToolCall.problem(): String? = when (val body = body) {
    is ToolBody.Shell -> when {
        body.timedOut -> "Timed out"
        body.signal != null -> "Signal ${body.signal}"
        body.exit != null && body.exit != 0 -> "Exit ${body.exit}"
        else -> null
    }
    is ToolBody.Changes -> if (body.applied) null else "Not applied"
    is ToolBody.Fields -> if (body.failed) "Returned an error" else null
    is ToolBody.Search -> if (body.matches == 0 && body.scanned == null) "Nothing found" else null
    else -> null
}

internal fun ToolCall.summary(): ToolSummary {
    val problem = problem()
    val verb = verb()
    val state = when (status) {
        ToolStatus.Pending -> when (stage) {
            DRAFTING -> "Drafting"
            AWAITING_APPROVAL -> "Approval needed"
            else -> "Waiting"
        }
        ToolStatus.Running -> "Running"
        ToolStatus.Done -> problem ?: "Done"
        ToolStatus.Failed -> OUTCOMES[outcome] ?: problem ?: "Failed"
    }
    val tone = when (status) {
        ToolStatus.Pending, ToolStatus.Running -> ToolTone.Busy
        ToolStatus.Done -> if (problem == null) ToolTone.Done else ToolTone.Warning
        ToolStatus.Failed -> if (outcome == "cancelled") ToolTone.Warning else ToolTone.Failed
    }
    val qualifier = state.takeUnless { status == ToolStatus.Running || (status == ToolStatus.Done && problem == null) }
    val took = durationMs?.takeIf { status == ToolStatus.Done || status == ToolStatus.Failed }?.let(::elapsed)
    val detail = listOfNotNull(qualifier, annotation?.let(::resultHolds), took).joinToString(SEPARATOR)
    val changes = body as? ToolBody.Changes
    return ToolSummary(
        verb = verb,
        target = target(verb),
        state = state,
        detail = detail.ifEmpty { null },
        tone = tone,
        added = changes?.files?.sumOf { it.added },
        removed = changes?.files?.sumOf { it.removed },
    )
}

private fun ToolCall.verb(): String? {
    val verbs = hints?.verbs ?: return hints?.label
    return when (status) {
        ToolStatus.Pending -> if (stage == DRAFTING) verbs.present else verbs.plain
        ToolStatus.Running -> verbs.present
        ToolStatus.Done -> if ((body as? ToolBody.Changes)?.applied == false) verbs.plain else verbs.past
        ToolStatus.Failed -> verbs.plain
    }
}

private fun ToolCall.target(verb: String?): String {
    if (body is ToolBody.Todos) return "task list"
    val titled = (if (verb != null && title.startsWith("$verb ")) title.substring(verb.length + 1) else title).trim()
    val unnamed = titled.isEmpty() || title == UNNAMED_TITLE || title == verb || title == hints?.label || namesTool(titled, tool)
    return oneLine(if (unnamed) argumentTarget(input) ?: titled else titled)
}

private fun namesTool(text: String, tool: String?): Boolean {
    if (tool.isNullOrEmpty()) return false
    val words = tool.lowercase(Locale.ROOT).split(NAME_PARTS)
    return text.lowercase(Locale.ROOT).split(NAME_PARTS).all { it in words }
}

private fun argumentTarget(input: String?): String? {
    val arguments = try {
        JSONObject(input ?: return null)
    } catch (_: JSONException) {
        return null
    }
    return TARGET_ARGUMENTS.firstNotNullOfOrNull { key -> arguments.text(key)?.takeIf { it.isNotBlank() } }
}

internal fun resultHolds(annotation: String): String? {
    val at = annotation.lastIndexOf(SEPARATOR)
    val last = if (at < 0) annotation else annotation.substring(at + SEPARATOR.length)
    if (!ESTIMATE.matches(last)) return oneLine(annotation).ifEmpty { null }
    return if (at < 0) null else oneLine(annotation.substring(0, at))
}

internal fun elapsed(millis: Long): String {
    if (millis < TENTH_SECOND_MS) return "<0.1s"
    val seconds = millis / MILLIS_PER_SECOND
    if (seconds < SHORT_SECONDS) return String.format(Locale.ROOT, "%.1fs", seconds)
    val whole = seconds.toLong()
    return if (whole < SECONDS_PER_MINUTE) "${whole}s" else "${whole / SECONDS_PER_MINUTE}m ${whole % SECONDS_PER_MINUTE}s"
}
