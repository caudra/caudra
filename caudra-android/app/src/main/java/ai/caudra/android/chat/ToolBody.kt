package ai.caudra.android.chat

import ai.caudra.android.apps.byteSize
import ai.caudra.android.apps.visibleText
import ai.caudra.android.spaces.SpaceBlock
import ai.caudra.android.spaces.spaceBlock
import org.json.JSONArray
import org.json.JSONObject

internal const val MAX_DEPTH = 3
private const val MAX_ITEMS = 100
private const val MAX_LINES = 400
private const val MAX_LINE_CHARS = 2000
private const val MAX_LABEL_CHARS = 240
internal const val MAX_SCRIPT_CHARS = 8192
private const val CONTEXT_LINES = 3
private const val PERCENT = 100
private const val ELLIPSIS = "…"
private const val REPLACEMENT = "\uFFFD"
private const val SCRIPT_LIVE = "script"
private const val SHELL_KIND = "shell"
private const val MAX_REPORTS = 20
private val TEXT_BLOCKS = setOf("text", "excerpt")
private val CONTROL = Regex("[\\u0000-\\u0008\\u000b-\\u001f\\u007f-\\u009f]")
private val HUNK = Regex("""^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@""")
private val DOCUMENT_KINDS = setOf("Typst", "Pdf", "Docs", "Sheet", "Drawing", "Graph")

internal data class Clip(val lines: List<String>, val hidden: Int) {
    val text: String get() = lines.joinToString("\n")
}

internal enum class Mark { Context, Added, Removed, Gap }

internal data class PatchLine(val mark: Mark, val text: String, val number: Int? = null)

internal data class FileChange(val path: String, val added: Int, val removed: Int, val lines: List<PatchLine>, val hidden: Int, val partial: Boolean)

internal data class SearchLine(val number: Int, val text: String, val match: Boolean, val gap: Boolean)

internal data class SearchFile(val path: String, val lines: List<SearchLine>)

internal enum class TodoState { Pending, Active, Done, Cancelled }

internal data class Todo(val text: String, val state: TodoState, val urgent: Boolean)

internal data class TaskItem(
    val label: String, val state: String, val preview: List<Span>?, val result: Clip?, val durationMs: Long? = null, val reports: List<Clip> = emptyList(),
)

internal data class Field(val label: String, val value: String)

internal data class NestedCall(
    val name: String, val summary: String, val tone: ToolTone, val script: String?, val body: ToolBody?, val error: String?,
    val scriptPreview: Boolean = false, val index: Int = 0, val durationMs: Long? = null, val annotation: String? = null,
    val refusal: SpaceBlock? = null,
)

internal data class Verbs(val plain: String, val present: String, val past: String)

internal data class CardHints(
    val label: String?,
    val verbs: Verbs?,
    val script: Boolean,
    val family: String? = null,
) {
    companion object {
        fun parse(card: JSONObject): CardHints {
            val verbs = card.optJSONObject("verbs")?.let { verbs ->
                val plain = verbs.text("plain") ?: return@let null
                val present = verbs.text("present") ?: return@let null
                val past = verbs.text("past") ?: return@let null
                Verbs(oneLine(plain), oneLine(present), oneLine(past))
            }
            return CardHints(
                label = card.text("label")?.takeIf { it.isNotBlank() }?.let(::oneLine),
                verbs = verbs,
                script = card.text("live") == SCRIPT_LIVE,
                family = card.text("family"),
            )
        }
    }
}

internal sealed interface ToolBody {
    /** What the card of a call says, where the phone kept no more of it. */
    data class Folded(val summary: ToolSummary) : ToolBody
    data class Text(val text: Clip, val prose: Boolean) : ToolBody
    data class Read(val path: String, val start: Int, val text: Clip, val total: Int) : ToolBody
    data class Changes(val files: List<FileChange>, val applied: Boolean, val proposed: Boolean) : ToolBody
    data class Search(val files: List<SearchFile>, val matches: Int, val fileCount: Int, val scanned: Int?, val hidden: Int) : ToolBody
    data class Shell(
        val stdout: Clip,
        val stderr: Clip,
        val filtered: Clip?,
        val saved: Int?,
        val exit: Int?,
        val signal: Int?,
        val timedOut: Boolean,
        val workdir: String?,
        val limited: Boolean,
        val durationMs: Long? = null,
        val cuts: List<String> = emptyList(),
        val timeoutMs: Long? = null,
    ) : ToolBody
    data class Todos(val items: List<Todo>) : ToolBody
    data class Tasks(val items: List<TaskItem>) : ToolBody
    data class Calls(val calls: List<NestedCall>, val note: String?) : ToolBody
    data class Snippet(
        val source: String?, val calls: List<NestedCall>, val printed: Clip?, val returned: Clip?, val ending: String?,
        val durationMs: Long? = null, val timedOut: Boolean = false, val timeoutSeconds: Int? = null,
    ) : ToolBody
    data class Entries(val path: String, val names: List<String>, val hidden: Int, val outline: Clip?) : ToolBody
    data class Fields(val title: String?, val fields: List<Field>, val text: Clip?, val failed: Boolean, val prose: Boolean = false) : ToolBody
    data class Sections(val sections: List<ProseSection>) : ToolBody
    data class Media(val caption: String, val image: ToolImage? = null) : ToolBody
}

internal fun visible(text: String): String = visibleText(CONTROL.replace(text.replace("\r\n", "\n"), REPLACEMENT))

private fun shown(text: String, limit: Int = MAX_LINE_CHARS): String =
    visible(if (text.length > limit) cut(text, limit) + ELLIPSIS else text)

internal fun oneLine(text: String): String = shown(text.replace('\n', ' ').trim(), MAX_LABEL_CHARS)

internal fun clipOf(text: String, limit: Int = MAX_LINES): Clip {
    if (text.isEmpty()) return Clip(emptyList(), 0)
    val end = if (text.endsWith('\n')) text.length - 1 else text.length
    val lines = ArrayList<String>()
    var chars = 0
    var start = 0
    while (start <= end && lines.size < limit && chars < SHOWN_CHARS) {
        val stop = text.indexOf('\n', start).let { if (it == -1 || it > end) end else it }
        val line = text.substring(start, stop).removeSuffix("\r")
        lines += shown(line)
        chars += line.length + 1
        start = stop + 1
    }
    if (start > end) return Clip(lines, 0)
    var hidden = 1
    var at = text.indexOf('\n', start)
    while (at in 0 until end && hidden < COUNTED_LINES) {
        hidden++
        at = text.indexOf('\n', at + 1)
    }
    return Clip(lines, hidden)
}

internal fun tailOf(text: String): Clip {
    if (text.isEmpty()) return Clip(emptyList(), 0)
    val all = text.removeSuffix("\n").split('\n')
    var chars = 0
    var from = all.size
    while (from > 0 && all.size - from < MAX_LINES && chars < SHOWN_CHARS) chars += all[--from].length + 1
    return Clip(all.subList(from, all.size).map { shown(it.removeSuffix("\r")) }, from)
}

private fun clipLines(array: JSONArray?): Clip {
    if (array == null) return Clip(emptyList(), 0)
    val lines = (0 until minOf(array.length(), MAX_LINES)).map { shown(array.opt(it) as? String ?: "") }
    return Clip(lines, array.length() - lines.size)
}

private fun JSONObject.count(name: String): Int? = (opt(name) as? Number)?.toInt()

private fun JSONObject.millis(name: String = "duration_ms") = (opt(name) as? Number)?.toLong()?.takeIf { it >= 0 }

private fun JSONObject.firstObjects(name: String, limit: Int = MAX_ITEMS): List<JSONObject> {
    val array = optJSONArray(name) ?: return emptyList()
    return (0 until minOf(array.length(), limit)).mapNotNull { array.optJSONObject(it) }
}

private fun JSONObject.clipped(name: String): Clip? = text(name)?.takeIf { it.isNotEmpty() }?.let { clipOf(it) }

private fun JSONObject.prose(name: String): Clip? = text(name)?.takeIf(String::isNotBlank)?.let(::proseOf)

private fun sections(items: List<JSONObject>, title: String, body: String): ToolBody.Sections? =
    items.mapNotNull { item -> item.prose(body)?.let { ProseSection(oneLine(item.text(title).orEmpty()), it) } }
        .takeIf { it.isNotEmpty() }?.let { ToolBody.Sections(it) }

private fun document(value: JSONObject): ToolBody.Fields {
    val markdown = value.text("action") == "read" && value.text("to") == "markdown"
    return ToolBody.Fields(value.text("path")?.let(::oneLine), emptyList(), if (markdown) value.prose("text") else value.clipped("text"), false, prose = markdown)
}

private fun compact(value: Any?): String = when (value) {
    null, JSONObject.NULL -> "null"
    is String -> oneLine(value)
    is Number, is Boolean -> value.toString()
    else -> oneLine(value.toString())
}

private fun fieldsOf(value: JSONObject): List<Field> =
    value.keys().asSequence().take(MAX_ITEMS).map { Field(oneLine(it), compact(value.opt(it))) }.toList()

internal fun scriptText(text: String): String = visible(if (text.length > MAX_SCRIPT_CHARS) cut(text, MAX_SCRIPT_CHARS) + ELLIPSIS else text)

internal fun toolBody(output: JSONObject, depth: Int = 0): ToolBody? {
    val kind = output.keys().asSequence().singleOrNull() ?: return null
    val value = output.opt(kind)
    val fields = value as? JSONObject
    return when (kind) {
        "Plain", "ReadDir" -> fields?.clipped("text")?.let { ToolBody.Text(it, false) }
        "Markdown" -> fields?.prose("text")?.let { ToolBody.Text(it, true) }
        "Skill" -> fields?.let { skill -> skill.prose("body")?.let { ToolBody.Fields(skill.text("location")?.let(::oneLine), emptyList(), it, false, prose = true) } }
        "Instructions" -> fields?.let { sections(it.firstObjects("blocks"), "path", "content") }
        "ReadCode" -> fields?.let {
            ToolBody.Read(oneLine(it.text("path").orEmpty()), it.count("start_line") ?: 1, clipLines(it.optJSONArray("lines")), it.count("total_lines") ?: 0)
        }
        "WriteCode" -> fields?.let { ToolBody.Changes(listOf(written(it)), applied = true, proposed = false) }
        "Diff" -> fields?.let {
            ToolBody.Changes(listOf(diffChange(it.text("path").orEmpty(), it.text("before").orEmpty(), it.text("after").orEmpty())), applied = true, proposed = false)
        }
        "Patch" -> fields?.let { ToolBody.Changes(it.firstObjects("files").map(::patchChange), applied = it.opt("applied") != false, proposed = false) }
        "GrepResult" -> fields?.let(::search)
        "Shell" -> fields?.let(::shell)
        "TodoList" -> (value as? JSONArray)?.let { ToolBody.Todos(todos(it)) }
        "Tasks" -> (value as? JSONArray)?.let(::tasks)
        "Batch" -> fields?.let { ToolBody.Calls(it.firstObjects("entries").mapIndexed { i, entry -> batchCall(entry, depth, i) }, it.text("text")?.takeIf(String::isNotBlank)?.let(::oneLine)) }
        "Code" -> fields?.let { snippet(it, depth) }
        "Index" -> fields?.let(::index)
        "Mcp" -> fields?.let(::mcp)
        "Environment" -> fields?.let(::environment)
        "Memory" -> fields?.let(::memory)
        "Answers" -> answers(value)
        "Image", "SavedImage" -> fields?.let { imageResult(kind, it) }
        "HtmlRender", "SvgRender" -> fields?.let { artifactSource(kind, it) } ?: ToolBody.Media("Preview unavailable")
        in DOCUMENT_KINDS -> fields?.let(::document)
        else -> fallback(value)
    }
}

private fun fallback(value: Any?): ToolBody? = when (value) {
    is String -> if (value.isEmpty()) null else ToolBody.Text(clipOf(value), false)
    is JSONObject -> value.clipped("text")?.let { ToolBody.Text(it, false) } ?: ToolBody.Fields(null, fieldsOf(value), null, false)
    is JSONArray -> ToolBody.Fields(null, (0 until minOf(value.length(), MAX_ITEMS)).map { Field("${it + 1}", compact(value.opt(it))) }, null, false)
    else -> null
}

/** What a space blocked, which Caudra puts beside the text of an output. A Lua tool writes that place itself, so its output is not asked. */
private fun outputRefusal(output: JSONObject?): SpaceBlock? =
    spaceBlock(output?.optJSONObject("Plain")?.takeIf { it.isNull("lua_provenance") }?.optJSONObject("state")?.optJSONObject("refusal"))

/** Everything spaces blocked in a call, each thing once. A deferred output lists it, also for the calls inside it.
 * Of several refused commands, one that only reads stays, because it offers more to allow. */
internal fun outputRefusals(output: JSONObject): List<SpaceBlock> =
    if (output.opt("deferred") == true) output.firstObjects("refusals").mapNotNull { spaceBlock(it.optJSONObject("refusal")) }
        .sortedByDescending { it.reads }.distinctBy { it.copy(reads = false) }
    else listOfNotNull(outputRefusal(output))

internal fun previewBody(preview: JSONObject): ToolBody? {
    if (preview.has("deferred")) return null
    preview.optJSONArray("todos")?.let { return ToolBody.Todos(todos(it)) }
    if (preview.optJSONArray("patch") != null) return ToolBody.Changes(preview.firstObjects("patch").map(::patchChange), applied = true, proposed = true)
    if (preview.optJSONArray("roster") != null) return ToolBody.Calls(preview.firstObjects("roster").mapIndexed { i, entry -> batchCall(entry, 0, i) }, null)
    return null
}

internal fun contentBody(content: JSONArray?): ToolBody? {
    if (content == null) return null
    val blocks = (0 until minOf(content.length(), MAX_ITEMS)).mapNotNull { content.optJSONObject(it) }
    val files = blocks.filter { it.text("type") == "diff" && it.text("newText") != null }
        .map { diffChange(it.text("path").orEmpty(), it.text("oldText").orEmpty(), it.text("newText").orEmpty()) }
    if (files.isNotEmpty()) return ToolBody.Changes(files, applied = true, proposed = false)
    for (item in blocks) {
        if (item.text("type") != "content") continue
        val block = item.optJSONObject("content") ?: continue
        if (block.text("type") != "image" || block.text("mimeType") !in IMAGE_TYPES) continue
        val media = block.optJSONObject("_meta")?.optJSONObject("caudra")?.optJSONObject("media")
        val image = if (media != null) storedImage(media) else inlineImage(block.text("mimeType"), block.text("data"))
        if (image != null) return ToolBody.Media("Image", image)
    }
    return null
}

private fun written(value: JSONObject): FileChange {
    val lines = clipLines(value.optJSONArray("lines"))
    val total = lines.lines.size + lines.hidden
    return FileChange(oneLine(value.text("path").orEmpty()), total, 0, lines.lines.mapIndexed { index, line -> PatchLine(Mark.Added, line, index + 1) }, lines.hidden, false)
}

private fun capped(path: String, lines: List<PatchLine>, added: Int, removed: Int, partial: Boolean): FileChange {
    val shown = lines.take(MAX_LINES)
    return FileChange(oneLine(path), added, removed, shown, lines.size - shown.size, partial)
}

internal fun diffChange(path: String, before: String, after: String): FileChange {
    val lines = ArrayList<PatchLine>()
    var added = 0
    var removed = 0
    for (line in lineDiff(before, after).lines) {
        val mark = when (line.change) {
            Change.Same -> Mark.Context
            Change.Added -> Mark.Added.also { added++ }
            Change.Removed -> Mark.Removed.also { removed++ }
        }
        lines += PatchLine(mark, shown(line.text))
    }
    return capped(path, folded(lines), added, removed, false)
}

private fun folded(lines: List<PatchLine>): List<PatchLine> = buildList {
    var index = 0
    while (index < lines.size) {
        if (lines[index].mark != Mark.Context) {
            add(lines[index++])
            continue
        }
        var end = index
        while (end < lines.size && lines[end].mark == Mark.Context) end++
        val head = if (index == 0) 0 else CONTEXT_LINES
        val tail = if (end == lines.size) 0 else CONTEXT_LINES
        val hidden = end - index - head - tail
        if (hidden > 1) {
            addAll(lines.subList(index, index + head))
            add(PatchLine(Mark.Gap, unchanged(hidden)))
            addAll(lines.subList(end - tail, end))
        } else addAll(lines.subList(index, end))
        index = end
    }
}

internal fun unchanged(count: Int) = "$count unchanged ${if (count == 1) "line" else "lines"}"

internal fun patchChange(file: JSONObject): FileChange {
    val lines = ArrayList<PatchLine>()
    var added = 0
    var removed = 0
    var old = 0
    var new = 0
    var numbered = false
    val patch = file.text("patch").orEmpty()
    var started = !patch.startsWith("---") && !patch.startsWith("diff ")
    for (raw in patch.removeSuffix("\n").lineSequence()) {
        val hunk = HUNK.find(raw)
        when {
            hunk != null -> {
                old = hunk.groupValues[1].toIntOrNull() ?: 0
                new = hunk.groupValues[2].toIntOrNull() ?: 0
                numbered = true
                started = true
                val section = raw.substring(hunk.range.last + 1).trim()
                lines += PatchLine(Mark.Gap, if (section.isEmpty()) "Line $new" else "Line $new · ${oneLine(section)}")
            }
            !started || raw.startsWith('\\') -> Unit
            raw.startsWith('+') -> {
                added++
                lines += PatchLine(Mark.Added, shown(raw.substring(1)), new.takeIf { numbered })
                new++
            }
            raw.startsWith('-') -> {
                removed++
                lines += PatchLine(Mark.Removed, shown(raw.substring(1)), old.takeIf { numbered })
                old++
            }
            else -> {
                lines += PatchLine(Mark.Context, shown(raw.removePrefix(" ")), new.takeIf { numbered })
                old++
                new++
            }
        }
    }
    return capped(file.text("path") ?: "Change", lines, file.count("additions") ?: added, file.count("deletions") ?: removed, file.opt("truncated") == true)
}

private fun search(value: JSONObject): ToolBody.Search {
    val entries = value.optJSONArray("entries") ?: JSONArray()
    val files = ArrayList<SearchFile>()
    var matches = 0
    var hidden = 0
    var budget = MAX_LINES
    for (index in 0 until entries.length()) {
        val entry = entries.optJSONObject(index) ?: continue
        val lines = ArrayList<SearchLine>()
        entry.objects("groups").forEachIndexed { group, block ->
            block.objects("lines").forEachIndexed { at, line ->
                val match = line.opt("is_match") == true
                if (match) matches++
                if (budget > 0 && files.size < MAX_ITEMS) {
                    lines += SearchLine(line.count("line_nr") ?: 0, shown(line.text("text").orEmpty()), match, group > 0 && at == 0)
                    budget--
                } else hidden++
            }
        }
        if (lines.isNotEmpty()) files += SearchFile(oneLine(entry.text("path").orEmpty()), lines)
    }
    return ToolBody.Search(files, matches, entries.length(), value.optJSONObject("capped")?.count("files_scanned"), hidden)
}

private fun JSONObject.streamCut(stream: String): String? {
    if (!optBoolean("${stream}_capture_truncated") && !optBoolean("${stream}_preview_truncated")) return null
    val printed = optLong("${stream}_utf8_bytes")
    val kept = text(stream).orEmpty().toByteArray().size.toLong()
    return if (printed > kept) "$stream truncated: kept the last ${byteSize(kept)} of ${byteSize(printed)}" else "$stream truncated"
}

private fun shell(value: JSONObject): ToolBody.Shell {
    val filter = value.optJSONObject("filter")?.takeIf { value.text("model_text") != null }
    val saved = filter?.let {
        val before = it.count("unfiltered_utf8_bytes") ?: 0
        val after = it.count("filtered_utf8_bytes") ?: 0
        if (before == 0) 0 else (PERCENT.toLong() * (before - after) / before).toInt().coerceIn(0, PERCENT)
    }
    return ToolBody.Shell(
        stdout = tailOf(value.text("stdout").orEmpty()),
        stderr = tailOf(value.text("stderr").orEmpty()),
        filtered = if (filter == null) null else tailOf(value.text("model_text").orEmpty()),
        saved = saved,
        exit = value.count("exit_code"),
        signal = value.count("signal"),
        timedOut = value.opt("timed_out") == true,
        workdir = value.text("relative_workdir")?.takeIf(String::isNotBlank)?.let(::visible),
        limited = value.opt("output_limit_exceeded") == true,
        durationMs = value.millis(),
        timeoutMs = value.millis("timeout_ms"),
        cuts = listOfNotNull(value.streamCut("stdout"), value.streamCut("stderr")),
    )
}

private fun todos(array: JSONArray): List<Todo> = (0 until minOf(array.length(), MAX_ITEMS)).mapNotNull { array.optJSONObject(it) }.map {
    val state = when (it.text("status")) {
        "in_progress" -> TodoState.Active
        "completed" -> TodoState.Done
        "cancelled" -> TodoState.Cancelled
        else -> TodoState.Pending
    }
    Todo(oneLine(it.text("content").orEmpty()), state, it.text("priority") == "high")
}

private fun tasks(array: JSONArray): ToolBody.Tasks = ToolBody.Tasks((0 until minOf(array.length(), MAX_ITEMS)).mapNotNull { array.optJSONObject(it) }.map(::task))

private fun task(card: JSONObject): TaskItem {
    val result = card.optJSONObject("result")?.let { taskResult(it, card.text("kind") == SHELL_KIND) }
        ?: card.text("result_preview")?.takeIf(String::isNotBlank)?.let { codeFence(JSON_LANGUAGE, it) }
    val reports = card.strings("reports").filter(String::isNotBlank).take(MAX_REPORTS)
    return TaskItem(
        label = oneLine(card.text("label") ?: card.text("task_id").orEmpty()),
        state = oneLine(card.text("state").orEmpty().replace('_', ' ')),
        preview = (result ?: reports.firstOrNull())?.let { previewSpans(it).ifEmpty { null } },
        result = result?.let(::proseOf),
        durationMs = card.millis(),
        reports = reports.map(::proseOf),
    )
}

private fun taskResult(outcome: JSONObject, shell: Boolean): String? = when (val output = outcome.opt("output")) {
    is String -> output.takeIf(String::isNotBlank)?.let { if (shell) codeFence("", it) else it }
    null, JSONObject.NULL -> outcome.text("error")?.takeIf(String::isNotBlank)
    else -> jsonFence(output)
}

internal fun ToolBody?.progress(event: JSONObject, path: List<Int>, depth: Int = 0): ToolBody? {
    val calls = when (this) {
        is ToolBody.Calls -> calls
        is ToolBody.Snippet -> calls
        null -> emptyList()
        else -> return null
    }
    val index = path.getOrNull(depth) ?: (event.opt("index") as? Int) ?: return null
    if (index !in 0 until MAX_ITEMS) return null
    val slot = calls.binarySearchBy(index) { it.index }
    val previous = calls.getOrNull(slot)
    val next = when {
        depth < path.size -> {
            if (previous == null || !previous.tone.active) return null
            previous.copy(body = previous.body.progress(event, path, depth + 1) ?: return null)
        }
        event.text("type") == "batch_progress" -> batchCall(event.optJSONObject("entry") ?: return null, depth, index)
        else -> codeCall(event.optJSONObject("call") ?: return null, depth, index)
    }
    if (previous != null && !previous.tone.active && next.tone.active) return null
    val changed = calls.toMutableList()
    if (slot < 0) changed.add(-slot - 1, next) else changed[slot] = next
    return when (this) {
        is ToolBody.Calls -> copy(calls = changed)
        is ToolBody.Snippet -> copy(calls = changed)
        else -> if (event.text("type") == "batch_progress") ToolBody.Calls(changed, null)
            else ToolBody.Snippet(null, changed, null, null, null)
    }
}

internal fun ToolBody?.cancelled(): ToolBody? = when (this) {
    is ToolBody.Calls -> copy(calls = calls.map(::cancelled))
    is ToolBody.Snippet -> copy(calls = calls.map(::cancelled))
    else -> this
}

private fun cancelled(call: NestedCall) =
    if (call.tone.active) call.copy(tone = ToolTone.Cancelled, body = call.body.cancelled()) else call

private fun nestedTone(status: String?, body: ToolBody?): ToolTone = when (status) {
    "Drafting" -> ToolTone.Drafting
    "AwaitingApproval" -> ToolTone.Approval
    "Running", "running" -> ToolTone.Running
    "Success", "success" -> if (body.problem() == null) ToolTone.Done else ToolTone.Warning
    "Error", "error", "refused" -> ToolTone.Failed
    "Cancelled", "cancelled" -> ToolTone.Cancelled
    else -> ToolTone.Queued
}

private fun batchCall(entry: JSONObject, depth: Int, index: Int): NestedCall {
    val input = entry.optJSONObject("input")?.let { it.optJSONObject("Script") ?: it.optJSONObject("Code") }
    val source = input?.text("code")
    val script = source?.let(::scriptText)
    val body = entry.optJSONObject("output")?.takeIf { depth < MAX_DEPTH }?.let { toolBody(it, depth + 1) }
    return NestedCall(
        index = index,
        name = oneLine(entry.text("tool").orEmpty()),
        durationMs = entry.millis(),
        annotation = entry.text("annotation"),
        summary = oneLine(entry.text("summary").orEmpty()),
        tone = nestedTone(entry.text("status"), body),
        script = script,
        scriptPreview = script != source,
        body = body,
        error = null,
        refusal = outputRefusal(entry.optJSONObject("output")),
    )
}

private fun codeCall(call: JSONObject, depth: Int, index: Int): NestedCall {
    val hosted = call.optJSONObject("hosted")
    val output = hosted?.optJSONObject("output") ?: call.optJSONObject("output")?.let { JSONObject().put("Mcp", it) }
    val body = output?.takeIf { depth < MAX_DEPTH }?.let { toolBody(it, depth + 1) }
    return NestedCall(
        index = index,
        name = oneLine(hosted?.text("tool") ?: listOfNotNull(call.text("server"), call.text("tool")).joinToString(".")),
        durationMs = call.millis(),
        annotation = hosted?.text("annotation"),
        summary = oneLine(call.text("title") ?: hosted?.text("source").orEmpty()),
        tone = nestedTone(call.text("status"), body),
        script = null,
        body = body,
        error = (call.text("error") ?: call.text("failure"))?.let(::oneLine),
        refusal = spaceBlock(call.optJSONObject("refusal")),
    )
}

private fun snippet(value: JSONObject, depth: Int): ToolBody.Snippet {
    val outcome = value.optJSONObject("outcome") ?: JSONObject()
    val status = outcome.text("status")
    val ending = when (status) {
        "cancelled" -> "Cancelled"
        "raised" -> "Threw ${outcome.text("kind").orEmpty()}: ${outcome.text("message").orEmpty()}"
        "rejected" -> "Did not pass the type check: ${outcome.text("message").orEmpty()}"
        "limited" -> "Stopped at a limit: ${outcome.text("message").orEmpty()}"
        "unavailable" -> "Could not run: ${outcome.text("message").orEmpty()}"
        else -> null
    }
    return ToolBody.Snippet(
        source = value.text("code")?.takeIf(String::isNotBlank)?.let(::scriptText),
        calls = value.firstObjects("calls").mapIndexed { i, entry -> codeCall(entry, depth, i) },
        printed = value.clipped("stdout"),
        returned = value.clipped("result"),
        ending = ending?.let(::oneLine),
        durationMs = value.millis(),
        timedOut = status == "timed_out",
        timeoutSeconds = outcome.count("after_secs"),
    )
}

private fun index(value: JSONObject): ToolBody.Entries {
    val path = oneLine(value.text("relative_path") ?: value.text("path").orEmpty())
    if (value.text("kind") != "directory") {
        val lines = value.objects("lines").map { it.text("text").orEmpty() }
        return ToolBody.Entries(path, emptyList(), 0, clipOf(lines.joinToString("\n")))
    }
    val entries = value.firstObjects("entries", MAX_LINES).map {
        val name = oneLine(it.text("name").orEmpty())
        if (it.text("kind") == "directory") "$name/" else name
    }
    val total = maxOf(value.count("total_count") ?: 0, value.optJSONArray("entries")?.length() ?: 0)
    return ToolBody.Entries(path, entries, total - entries.size, null)
}

private fun mcp(value: JSONObject): ToolBody.Fields {
    val blocks = value.firstObjects("blocks")
    val prose = blocks.isNotEmpty() && blocks.all { it.text("kind") in TEXT_BLOCKS }
    val text = blocks.mapNotNull { block ->
        when (block.text("kind")) {
            "text", "excerpt" -> block.text("text")
            "resource" -> block.text("text") ?: block.text("uri")
            "resource_link" -> listOfNotNull(block.text("name"), block.text("uri")).joinToString(" · ")
            "image", "audio" -> "${block.text("kind")} · ${block.count("bytes") ?: 0} bytes"
            "structured" -> block.opt("value")?.toString()
            else -> null
        }
    }.joinToString("\n\n")
    val structured = value.opt("structured")
    val fields = when (structured) {
        is JSONObject -> fieldsOf(structured)
        null, JSONObject.NULL -> emptyList()
        else -> listOf(Field("Result", compact(structured)))
    }
    val shown = text.takeIf(String::isNotBlank)?.let { if (prose) proseOf(jsonOrProse(it)) else clipOf(it) }
    return ToolBody.Fields(value.text("title")?.let(::oneLine), fields, shown, value.opt("is_error") == true, prose)
}

private fun environment(value: JSONObject): ToolBody.Fields {
    val facts = value.firstObjects("facts").map { Field(oneLine(it.text("label").orEmpty()), oneLine(it.text("value").orEmpty())) }
    val commands = value.firstObjects("commands").map {
        Field(oneLine(it.text("id").orEmpty()), if (it.opt("available") == true) oneLine(it.text("version") ?: "Available") else "Missing")
    }
    return ToolBody.Fields(value.text("headline")?.let(::oneLine), facts + commands, value.clipped("summary"), false)
}

private fun memory(value: JSONObject): ToolBody? {
    if (value.text("kind") == "notes") sections(value.firstObjects("notes"), "name", "body")?.let { return it }
    val lines = when (value.text("kind")) {
        "lines" -> value.firstObjects("lines", MAX_LINES).map { it.text("text").orEmpty() }
        "hits" -> value.firstObjects("hits", MAX_LINES).map { listOfNotNull(it.text("name"), it.text("heading"), it.text("line")).joinToString(" · ") }
        "notes" -> value.firstObjects("notes").map { it.text("name").orEmpty() }
        "index" -> value.firstObjects("groups").map { group -> "${group.text("tag").orEmpty()}: ${group.objects("notes").joinToString(", ") { it.text("name").orEmpty() }}" }
        else -> emptyList()
    }
    val title = value.text("heading") ?: value.text("query")?.let { "Search · $it" }
    return ToolBody.Fields(title?.let(::oneLine), emptyList(), clipOf(lines.joinToString("\n")).takeIf { it.lines.isNotEmpty() }, false)
}

private fun answers(value: Any?): ToolBody.Fields? {
    val list = (value as? JSONArray) ?: (value as? JSONObject)?.optJSONArray("answers") ?: return null
    val fields = (0 until minOf(list.length(), MAX_ITEMS)).mapNotNull { list.optJSONObject(it) }
        .map { Field(oneLine(it.text("header").orEmpty()), oneLine(it.strings("labels").joinToString(", "))) }
    return ToolBody.Fields(null, fields, (value as? JSONObject)?.clipped("note"), false)
}
