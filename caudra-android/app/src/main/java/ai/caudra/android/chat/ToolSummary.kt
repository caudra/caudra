package ai.caudra.android.chat

import java.util.Locale
import org.json.JSONException
import org.json.JSONObject

private const val TIMED_OUT = "Timed out"
private const val UNNAMED_TITLE = "Tool call"
private const val SEPARATOR = " · "
private const val MILLIS_PER_SECOND = 1000.0
private const val TENTH_SECOND_MS = 100
private const val SHORT_SECONDS = 10
private const val SECONDS_PER_MINUTE = 60
private const val DRAFTING = "drafting"
private const val AWAITING_APPROVAL = "awaitingApproval"
private val NAME_PARTS = Regex("""[_.\-\s]+""")
private val TOOL_ID = Regex("""[a-z][a-z0-9]*_[a-z0-9_]+""")
private val TARGET_ARGUMENTS = listOf("symbol", "description", "task", "filePath", "pattern", "query", "url", "path", "command")
private val ACTIONS = mapOf(
    "file_read" to Verbs("Read", "Reading", "Read"),
    "file_grep" to Verbs("Search files", "Searching files", "Searched files"),
    "file_glob" to Verbs("Find files", "Finding files", "Looked for files"),
    "file_write" to Verbs("Write", "Writing", "Wrote"),
    "file_edit" to Verbs("Edit", "Editing", "Edited"),
    "file_apply_patch" to Verbs("Patch", "Patching", "Patched"),
    "file_index" to Verbs("Index", "Indexing", "Indexed"),
    "websearch" to Verbs("Search the web", "Searching the web", "Searched the web"),
    "webfetch" to Verbs("Fetch", "Fetching", "Fetched"),
    "source_code_refs" to Verbs("Trace references", "Tracing references", "Traced references"),
    "source_code_context" to Verbs("Search code", "Searching code", "Searched code"),
    "shell" to Verbs("Run", "Running", "Ran"),
    "code" to Verbs("Run code", "Running code", "Ran code"),
    "todo_write" to Verbs("Update", "Updating", "Updated"),
    "view_image" to Verbs("View", "Viewing", "Viewed"),
)
private val TOOL_NAMES = mapOf(
    "file_read" to "Read file", "file_write" to "Write file", "file_edit" to "Edit file", "file_index" to "Index file",
    "file_apply_patch" to "Apply patch", "shell" to "Shell command", "view_image" to "View image", "todo_write" to "Update task list",
    "task_control" to "Manage tasks", "request_secret" to "Request a secret", "python_execution" to "Run Python",
    "execution_environment" to "Execution environment", "tool_output" to "Retrieve output", "image_generate" to "Generate image",
)
private val OUTCOMES = mapOf(
    "timeout" to TIMED_OUT,
    "denied" to "Denied",
    "not_found" to "Not found",
    "invalid_input" to "Invalid input",
)

internal enum class ToolTone(val label: String) {
    Queued("Queued"), Drafting("Drafting"), Approval("Approval needed"), Running("Running"),
    Done("Done"), Warning("Warning"), Failed("Failed"), Cancelled("Cancelled");

    val active get() = this == Queued || this == Drafting || this == Approval || this == Running
}

internal data class ToolSummary(
    val verb: String?,
    val target: String,
    val state: String,
    val tone: ToolTone,
    val added: Int?,
    val removed: Int?,
) {
    val headline get() = listOfNotNull(verb, target.takeIf(String::isNotBlank)).joinToString(" ")
    val detail get() = state.takeIf { tone == ToolTone.Approval || !tone.active && tone != ToolTone.Done }
}

internal val ToolCall.expandable: Boolean get() = body !is ToolBody.Folded && (body != null || output != null || deferred != null || script != null)
internal val ToolCall.shell: Boolean get() = tool == "shell" || hints?.family == "shell" || body is ToolBody.Shell || kind == "execute" && tool == null

internal fun ToolBody?.hasArtifact(): Boolean = when (this) {
    is ArtifactSource -> true
    is ToolBody.Media -> image != null
    is ToolBody.Snippet -> calls.any { it.inlinePreview() }
    is ToolBody.Calls -> calls.any { it.inlinePreview() }
    else -> false
}

internal fun NestedCall.inlinePreview(): Boolean = (index == 0 || body !is ToolBody.Media) && body.hasArtifact()

internal fun ToolCall.opensByDefault(): Boolean = tool == "plan" || body.hasArtifact() || refusals.isNotEmpty()

internal fun ToolBody?.problem(): String? = when (this) {
    is ToolBody.Shell -> when {
        timedOut -> TIMED_OUT
        limited -> "Output limit reached"
        signal != null -> "Stopped by signal"
        exit != null && exit != 0 -> "Command failed"
        else -> null
    }
    is ToolBody.Snippet -> if (timedOut) TIMED_OUT else calls.problem()
    is ToolBody.Calls -> calls.problem()
    is ToolBody.Changes -> if (applied) null else "Not applied"
    is ToolBody.Fields -> if (failed) "Returned an error" else null
    is ToolBody.Search -> if (matches == 0 && scanned == null) "Nothing found" else null
    else -> null
}

private fun List<NestedCall>.problem(): String? {
    val failed = count { it.tone == ToolTone.Failed }
    if (failed > 0) return "$failed failed"
    return firstOrNull { it.tone == ToolTone.Warning }?.state
}

internal fun ToolCall.summary(): ToolSummary {
    if (body is ToolBody.Folded) return body.summary
    val problem = body.problem()
    val name = if (shell) "shell" else tool ?: hints?.family?.takeIf { it in ACTIONS }
        ?: title.takeIf { it in ACTIONS || it in TOOL_NAMES || kind == "other" && TOOL_ID.matches(it) }
    val verbs = ACTIONS[name] ?: hints?.verbs
    val verb = verbs?.let { verb(it) } ?: hints?.label?.takeUnless { namesTool(it, name) }
    val target = target(name, verb)
    val tone = when {
        status == ToolStatus.Failed -> if (outcome == "cancelled") ToolTone.Cancelled else ToolTone.Failed
        status == ToolStatus.Done -> if (problem == null) ToolTone.Done else ToolTone.Warning
        stage == AWAITING_APPROVAL -> ToolTone.Approval
        stage == DRAFTING -> ToolTone.Drafting
        status == ToolStatus.Running -> ToolTone.Running
        else -> ToolTone.Queued
    }
    val state = when (tone) {
        ToolTone.Failed -> OUTCOMES[outcome] ?: problem ?: tone.label
        ToolTone.Warning -> problem ?: tone.label
        else -> tone.label
    }
    val changes = body as? ToolBody.Changes
    return ToolSummary(
        verb = if (target.isBlank() && name != null) toolName(name) else verb,
        target = target,
        state = state,
        tone = tone,
        added = changes?.files?.sumOf { it.added },
        removed = changes?.files?.sumOf { it.removed },
    )
}

internal fun toolName(name: String): String {
    TOOL_NAMES[name]?.let { return it }
    ACTIONS[name]?.let { return it.plain }
    val parts = oneLine(name).removePrefix("mcp__").split("__", limit = 2)
    return parts.joinToString(SEPARATOR) { it.replace('_', ' ').replaceFirstChar(Char::uppercase) }.ifBlank { UNNAMED_TITLE }
}

private fun ToolCall.verb(verbs: Verbs): String {
    return when (status) {
        ToolStatus.Pending -> if (stage == DRAFTING) verbs.present else verbs.plain
        ToolStatus.Running -> verbs.present
        ToolStatus.Done -> if ((body as? ToolBody.Changes)?.applied == false) verbs.plain else verbs.past
        ToolStatus.Failed -> verbs.plain
    }
}

private fun ToolCall.target(name: String?, action: String?): String {
    if (body is ToolBody.Todos || name == "todo_write") return "task list"
    if (body is ToolBody.Calls && body.calls.isNotEmpty() && (title.equals("batch", true) || title == UNNAMED_TITLE)) {
        return if (body.calls.size == 1) "1 tool call" else "${body.calls.size} tool calls"
    }
    if (name == "shell" && script != null) {
        script.lineSequence().firstOrNull { it.isNotBlank() && !it.trimStart().startsWith('#') }?.let { return oneLine(it) }
    }
    val prefix = listOfNotNull(action, hints?.verbs?.let { verb(it) }, name).firstOrNull { title.startsWith("$it ") }
    val titled = if (prefix == null) title.trim() else title.drop(prefix.length).trim()
    val unnamed = titled.isEmpty() || title == UNNAMED_TITLE || title == action || title == hints?.label || namesTool(titled, name)
    val target = if (unnamed) argumentTarget(input) ?: script?.takeIf { name == "shell" } ?: when (body) {
        is ToolBody.Read -> body.path
        is ToolBody.Changes -> body.files.singleOrNull()?.path
        else -> null
    } else titled
    val text = oneLine(target ?: return if (name == null && action == null) titled else "")
    return when (name) {
        "file_grep", "websearch", "source_code_context", "source_code_refs" -> if (text.startsWith("for ")) text else "for $text"
        "file_glob" -> "matching $text"
        else -> text
    }
}

internal fun NestedCall.heading(): String {
    if (body is ArtifactSource) return if (body.svg) "SVG" else "Interactive HTML"
    val label = toolName(name)
    val detail = summary.removePrefix("$name ")
    return if (detail.isBlank() || namesTool(detail, name) || detail == label) label else "$label · $detail"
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

internal val NestedCall.state: String get() = when (tone) {
    ToolTone.Warning, ToolTone.Failed -> body.problem() ?: tone.label
    else -> tone.label
}

internal data class Execution(val title: String, val fields: List<Field>)

internal fun ToolCall.executionDetails(): List<Execution> = buildList {
    fun collect(title: String, state: String, duration: Long?, annotation: String?, body: ToolBody?, path: String) {
        val shell = body as? ToolBody.Shell
        val snippet = body as? ToolBody.Snippet
        add(Execution(title, buildList {
            add(Field("Status", state))
            (duration ?: shell?.durationMs ?: snippet?.durationMs)?.let { add(Field("Duration", elapsed(it))) }
            shell?.exit?.let { add(Field("Exit code", it.toString())) }
            shell?.signal?.let { add(Field("Signal", it.toString())) }
            shell?.workdir?.let { add(Field("Working directory", it)) }
            shell?.timeoutMs?.let { add(Field("Timeout", elapsed(it))) }
            snippet?.timeoutSeconds?.let { add(Field("Timeout", "${it}s")) }
            shell?.saved?.let { add(Field("Filtering", "$it% smaller")) }
            shell?.cuts?.forEach { add(Field("Capture", it)) }
            annotation?.takeIf(String::isNotBlank)?.let { add(Field("Result", oneLine(it))) }
        }))
        val children = (body as? ToolBody.Calls)?.calls ?: snippet?.calls.orEmpty()
        for (child in children) {
            val number = "$path${child.index + 1}"
            collect("$number · ${child.heading()}", child.state, child.durationMs, child.annotation, child.body, "$number.")
        }
        if (body is ToolBody.Tasks) body.items.forEachIndexed { index, task ->
            if (task.durationMs != null) collect("$path${index + 1} · ${task.label}", task.state, task.durationMs, null, null, "")
        }
    }
    val summary = summary()
    collect(summary.headline, summary.state, durationMs, annotation, body, "")
}

internal fun elapsed(millis: Long): String {
    if (millis < TENTH_SECOND_MS) return "<0.1s"
    val seconds = millis / MILLIS_PER_SECOND
    if (seconds < SHORT_SECONDS) return String.format(Locale.ROOT, "%.1fs", seconds)
    val whole = seconds.toLong()
    return if (whole < SECONDS_PER_MINUTE) "${whole}s" else "${whole / SECONDS_PER_MINUTE}m ${whole % SECONDS_PER_MINUTE}s"
}
