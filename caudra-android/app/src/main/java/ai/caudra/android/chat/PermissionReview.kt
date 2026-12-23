package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject

private const val UNTITLED_ASK = "Allow this tool call?"
internal const val WORKDIR = "Working directory"
private const val POSSIBLE_WORKDIRS = "Possible working directories"
private const val UNKNOWN_WORKDIR = "Working directory unknown"
private const val MAX_SHEET_LINES = 60
private const val MAX_BLANK_RUN = 3
private const val WORKDIR_ATTRIBUTE = "workdir"
private const val POSSIBLE_WORKDIRS_ATTRIBUTE = "possible_workdirs"
private const val SCOPES_HEADING = "Permission scopes:\n"
private const val KEYS_HEADING = "Keys:\n\n"
private const val PREVIEW_MIME = "image/png"
private const val SCOPE_WORKDIR = " # caudra-workdir["
private const val SCOPE_FRAME = " # caudra-frame["
private const val SHELL_QUESTION = "Allow shell command?"
private const val SHELL_BATCH_QUESTION = "Allow shell commands?"
private const val EDIT_QUESTION = "Allow editing a file?"
private const val READ_QUESTION = "Allow reading a file?"
private const val COMMAND_KIND = "command"
private const val EXECUTE_ACCESS = "execute"
private const val FENCED_MIN_LINES = 3
private const val MIN_FENCE_LENGTH = 3
private const val UTF8_ONE_BYTE = 0x80
private const val UTF8_TWO_BYTES = 0x800
private const val UTF8_THREE_BYTES = 0x10000
private val FRAME_LENGTH = Regex("(\\d+)]")
private val ACCESS_VERBS = mapOf("read" to "Read", "list" to "List", "write" to "Write", "execute" to "Run", "search" to "Search", "connect" to "Connect to")
private val KIND_NOUNS = mapOf("file" to "file", "directory" to "folder", "url" to "web address", "command" to "command", "query" to "query")
private val DERIVED_ATTRIBUTES = setOf("normalized_command", "confined_read", "opacity", "display_path")
private val KIND_QUESTIONS = mapOf("url" to "Allow fetching a web page?", "query" to "Allow a web search?")
private val ACCESS_QUESTIONS = mapOf("write" to EDIT_QUESTION, "list" to "Allow listing a folder?", "search" to "Allow searching files?")
private val FILE_KINDS = setOf("file", "directory")
private val TARGET_FIELDS = setOf("target", "access", "kind", "attributes")
private val OWN_TOOLS = setOf(
    "file_read", "file_glob", "file_grep", "file_write", "file_edit", "file_apply_patch", "file_index", "websearch", "webfetch",
    "tool_output", "shell", "python_execution", "source_code_context", "source_code_refs", "execution_environment", "task",
    "task_control", "automation", "batch", "todo_write", "skill", "question", "request_secret", "report_to_parent",
    "structured_output", "memory", "sessions", "list_sessions", "send_message", "publish_message", "read_topic",
    "work_assignment", "view_image", "image_generate", "code",
)

internal data class ShownTarget(val heading: String, val target: Clipped<String>, val lineCount: Int, val details: List<String>, val command: Boolean)

internal data class ShownScope(val scope: Clipped<String>, val lineCount: Int, val workdir: String?)

internal enum class LineBreak(val words: String) {
    Added("Adds a line break at the end."),
    Removed("Removes the line break at the end."),
}

internal sealed interface PermissionAction {
    data class Command(val command: Clipped<String>, val lineCount: Int, val workdir: String?) : PermissionAction
    data class Diff(val path: String, val wholeFile: Boolean, val lines: Clipped<List<DiffLine>>, val lineCount: Int, val finalLineBreak: LineBreak?) : PermissionAction
}

internal data class PermissionPreview(val image: String?, val keys: String?)

internal data class PermissionReview(
    val faithful: Boolean,
    val tool: String?,
    val title: String,
    val place: String?,
    val targets: List<ShownTarget>,
    val action: PermissionAction?,
    val input: Clipped<String>?,
    val notes: Clipped<String>?,
    val scopes: List<ShownScope>,
    val preview: PermissionPreview?,
)

private class ReadTarget(val shown: ShownTarget, val access: String, val kind: String, val value: String, val workdir: String?)

private class FoundAction(val action: PermissionAction, val shown: List<String>, val readable: Boolean, val command: String?)

private fun JSONObject.present(name: String): Any? = opt(name).takeUnless { it == null || it == JSONObject.NULL }

private fun lineCountOf(clipped: Clipped<String>): Int = clipped.shown.split("\n").size + clipped.hidden

private fun workdirLine(workdir: String): String = "$WORKDIR: $workdir"

internal fun linesNote(lineCount: Int): String? = if (lineCount > 1) "$lineCount lines" else null

internal fun cutNote(hidden: Int, uncounted: Boolean): String = when {
    uncounted && hidden > 0 -> "And more than $hidden lines."
    uncounted -> "And more lines."
    else -> "And $hidden more ${if (hidden == 1) "line" else "lines"}."
}

private fun possibleWorkdirs(value: String): List<String>? {
    if (!strictJson(value)) return null
    val parsed = runCatching { JSONObject(value) }.getOrNull() ?: return null
    if (parsed.keys().asSequence().any { it != "kind" && it != "symbolic_paths" }) return null
    val kind = parsed.opt("kind")
    if (kind == "unknown") return if (parsed.has("symbolic_paths")) null else emptyList()
    val paths = parsed.opt("symbolic_paths") as? JSONArray ?: return null
    val named = (0 until paths.length()).map { paths.opt(it) }
    val valid = kind == "known" && named.isNotEmpty() && named.all { it is String && it.isNotBlank() && safePreview(it) }
    return if (valid) named.map { it as String } else null
}

private fun detailsOf(attributes: Map<String, String>): List<String>? {
    val workdir = attributes[WORKDIR_ATTRIBUTE]
    val details = ArrayList<String>()
    for ((key, value) in attributes) {
        if (key == WORKDIR_ATTRIBUTE || key in DERIVED_ATTRIBUTES) continue
        if (key != POSSIBLE_WORKDIRS_ATTRIBUTE) {
            details += "$key: $value"
            continue
        }
        val possible = possibleWorkdirs(value) ?: return null
        if (possible.isEmpty()) details += UNKNOWN_WORKDIR
        else if (possible.size > 1 || possible[0] != workdir) details += "$POSSIBLE_WORKDIRS: ${possible.joinToString(", ")}"
    }
    return details
}

private fun targetOf(value: Any?): ReadTarget? {
    val row = value as? JSONObject ?: return null
    if (row.keys().asSequence().any { it !in TARGET_FIELDS }) return null
    val access = row.opt("access") as? String ?: return null
    val kind = row.opt("kind") as? String ?: return null
    val verb = ACCESS_VERBS[access] ?: return null
    val noun = KIND_NOUNS[kind] ?: return null
    val target = row.opt("target") as? String ?: return null
    if (target.isBlank() || !(if (kind == COMMAND_KIND) safeBlock(target) else safePreview(target))) return null
    val raw = row.present("attributes")
    val attributes = when (raw) {
        null -> emptyMap<String, String>()
        is JSONObject -> {
            if (!safePreview(raw)) return null
            raw.keys().asSequence().associateWith { raw.opt(it) as? String ?: return null }
        }
        else -> return null
    }
    val details = detailsOf(attributes) ?: return null
    val clipped = clipText(target)
    val shown = ShownTarget("$verb $noun", clipped, lineCountOf(clipped), details, kind == COMMAND_KIND)
    return ReadTarget(shown, access, kind, target, attributes[WORKDIR_ATTRIBUTE])
}

private fun shownTarget(target: ReadTarget, shared: String?): ShownTarget =
    if (target.workdir == null || target.workdir == shared) target.shown
    else target.shown.copy(details = listOf(workdirLine(target.workdir)) + target.shown.details)

private fun sharedWorkdir(action: PermissionAction?, targets: List<ReadTarget>, scopes: List<Pair<String, String?>>): String? {
    if (action !is PermissionAction.Command) return null
    val shared = action.workdir ?: targets.firstOrNull { it.workdir != null }?.workdir
    val sharing = targets.all { it.workdir == shared || (it.workdir == null && it.kind != COMMAND_KIND) } &&
        scopes.all { (_, workdir) -> workdir == null || workdir == shared }
    return if (sharing) shared else null
}

private fun repeatsAction(target: ReadTarget, command: String?, actionWorkdir: String?): Boolean =
    target.kind == COMMAND_KIND && target.access == EXECUTE_ACCESS && target.value == command &&
        target.workdir == actionWorkdir && target.shown.details.isEmpty()

private fun question(reached: List<ReadTarget>, shownCommands: Int): String? {
    if (reached.any { it.kind == COMMAND_KIND }) return if (shownCommands > 1) SHELL_BATCH_QUESTION else SHELL_QUESTION
    val first = reached.firstOrNull() ?: return null
    return KIND_QUESTIONS[first.kind] ?: ACCESS_QUESTIONS[first.access] ?: if (first.kind in FILE_KINDS) READ_QUESTION else null
}

private fun readable(text: String): Boolean {
    if (breaksUpTo(text, MAX_SHEET_LINES) >= MAX_SHEET_LINES) return false
    var blank = 0
    for (line in text.split("\n")) {
        blank = if (jsBlank(line)) blank + 1 else 0
        if (blank > MAX_BLANK_RUN) return false
    }
    return true
}

private fun finalLineBreak(oldText: String?, newText: String): LineBreak? {
    if (oldText.isNullOrEmpty() || newText.isEmpty() || oldText.endsWith("\n") == newText.endsWith("\n")) return null
    return if (newText.endsWith("\n")) LineBreak.Added else LineBreak.Removed
}

private fun actionOf(input: JSONObject): FoundAction? {
    val command = input.opt("command") as? String
    val named = input.opt(WORKDIR_ATTRIBUTE) as? String
    val workdir = named?.takeIf { safePreview(it) }
    if (command != null && safeBlock(command) && (!input.has(WORKDIR_ATTRIBUTE) || workdir != null)) {
        val clipped = clipText(command)
        val shown = if (workdir == null) listOf("command") else listOf("command", WORKDIR_ATTRIBUTE)
        return FoundAction(PermissionAction.Command(clipped, lineCountOf(clipped), workdir), shown, readable(command), command)
    }
    val path = (input.present("filePath") ?: input.opt("path")) as? String ?: return null
    val oldString = input.opt("oldString") as? String
    val newString = input.opt("newString") as? String
    val (oldText, newText) = when {
        oldString != null && newString != null -> oldString to newString
        else -> null to (input.opt("content") as? String ?: return null)
    }
    if (!safePreview(path) || !safeBlock(newText) || !safeBlock(oldText.orEmpty())) return null
    val lines = clipLines(lineDiff(oldText.orEmpty(), newText))
    val pathKey = if (input.opt("filePath") is String) "filePath" else "path"
    val shown = listOf(pathKey) + if (oldText == null) listOf("content") else listOf("oldString", "newString")
    val action = PermissionAction.Diff(path, oldText == null, lines, lines.shown.size + lines.hidden, finalLineBreak(oldText, newText))
    return FoundAction(action, shown, true, null)
}

private fun previewPart(item: JSONObject): PermissionPreview? {
    if (item.text("type") != "content") return null
    val block = item.optJSONObject("content") ?: return null
    if (block.text("type") == "image") {
        val data = block.text("data")?.takeIf { it.isNotBlank() } ?: return null
        return if (block.text("mimeType") == PREVIEW_MIME) PermissionPreview(data, null) else null
    }
    val text = block.text("text")
    if (block.text("type") != "text" || text == null || !text.startsWith(KEYS_HEADING) || !safeBlock(text)) return null
    val fenced = text.removePrefix(KEYS_HEADING).split("\n")
    val fence = fenced.first()
    if (fenced.size < FENCED_MIN_LINES || fence.length < MIN_FENCE_LENGTH || fence.any { it != '`' } || fenced.last() != fence) return null
    return PermissionPreview(null, fenced.subList(1, fenced.size - 1).joinToString("\n"))
}

private fun notesOf(content: List<JSONObject>): String? {
    val texts = content.map { item ->
        val block = item.optJSONObject("content")
        val text = block?.text("text")
        if (item.text("type") == "content" && block?.text("type") == "text" && text != null && safeBlock(text)) text else null
    }
    return if (texts.all { it != null }) texts.joinToString("\n\n") else null
}

private fun scopeList(notes: String): List<String>? {
    if (!notes.startsWith(SCOPES_HEADING)) return null
    val listed = notes.removePrefix(SCOPES_HEADING)
    if (!strictJson(listed)) return null
    val scopes = runCatching { JSONArray(listed) }.getOrNull() ?: return null
    val values = (0 until scopes.length()).map { scopes.opt(it) as? String ?: return null }
    val restated = if (values.isEmpty()) "[]" else values.joinToString(",\n", "[\n", "\n]") { "  ${jsQuote(it)}" }
    return if (restated == listed) values else null
}

private fun utf8Length(text: String): Long {
    var bytes = 0L
    var index = 0
    while (index < text.length) {
        val codePoint = text.codePointAt(index)
        bytes += when {
            codePoint < UTF8_ONE_BYTE -> 1
            codePoint < UTF8_TWO_BYTES -> 2
            codePoint < UTF8_THREE_BYTES -> 3
            else -> 4
        }
        index += Character.charCount(codePoint)
    }
    return bytes
}

private fun scopeParts(scope: String): Pair<String, String?> {
    val frame = scope.lastIndexOf(SCOPE_FRAME)
    val length = if (frame == -1) null else FRAME_LENGTH.matchEntire(scope.substring(frame + SCOPE_FRAME.length))
    if (length == null) return scope to null
    val digits = length.groupValues[1]
    val bytes = digits.toLongOrNull() ?: Long.MAX_VALUE
    val payload = scope.substring(0, frame)
    val marker = "$SCOPE_WORKDIR$digits]="
    var at = payload.lastIndexOf(marker)
    while (at != -1) {
        val size = utf8Length(payload.substring(at + marker.length))
        if (size == bytes) return payload.substring(0, at) to payload.substring(at + marker.length)
        if (size > bytes) break
        at = if (at == 0) -1 else payload.lastIndexOf(marker, at - 1)
    }
    return scope to null
}

/**
 * A call given as its input's JSON and its raw scopes, as a card shows it. [input] is what [command] and [workdir]
 * leave out, or all of it as sent where there is no command to show, and [scopes] those that say more than they do.
 */
internal data class CallText(val command: String?, val workdir: String?, val input: String?, val scopes: List<String>)

internal fun callText(input: String, scopes: List<String>): CallText {
    val raw = CallText(null, null, input, scopes)
    val parsed = if (strictJson(input)) runCatching { JSONObject(input) }.getOrNull() ?: return raw else return raw
    val command = parsed.remove("command") as? String ?: return raw
    val workdir = parsed.remove(WORKDIR_ATTRIBUTE).takeUnless { it == JSONObject.NULL }
    val parts = scopes.map(::scopeParts)
    val named = (listOf(workdir) + parts.map { it.second }).filterNotNull()
    if (!safeBlock(command) || !readable(command) || !named.all { it is String && safePreview(it) } || !safePreview(parsed)) return raw
    val shared = named.firstOrNull() as String?
    val shown = parts.mapNotNull { (scope, dir) ->
        when {
            dir != null && dir != shared -> "$scope\n${workdirLine(dir)}"
            scope != command -> scope
            else -> null
        }
    }
    return CallText(command, shared, if (parsed.length() > 0) jsStringify(parsed) else null, shown)
}

private fun titleOf(tool: String?, serverTitle: String?, asked: String?): String = when {
    tool == null -> serverTitle ?: UNTITLED_ASK
    tool in OWN_TOOLS -> asked ?: "Allow ${toolName(tool)}?"
    serverTitle == null -> "Allow $tool?"
    else -> "$tool: $serverTitle"
}

internal fun permissionPlace(toolCall: JSONObject): String? {
    val place = toolCall.optJSONObject("_meta")?.optJSONObject("caudra")?.opt("permissionPlace") as? String
    return place?.takeIf { it.isNotBlank() && safePreview(it) }
}

internal fun permissionReview(toolCall: JSONObject, replaced: Boolean, optionNames: List<String>): PermissionReview {
    val meta = toolCall.optJSONObject("_meta")?.optJSONObject("caudra")
    val rows = meta?.opt("permissionTargets") as? JSONArray
    val read = rows?.let { (0 until it.length()).map { index -> targetOf(it.opt(index)) } } ?: emptyList()
    val reached = if (read.all { it != null }) read.filterNotNull() else emptyList()
    val tool = (meta?.opt("permissionTool") as? String)?.takeIf { it.isNotBlank() && safePreview(it) }
    val serverTitle = toolCall.text("title")?.takeIf { it.isNotEmpty() && safePreview(it) }
    val input = toolCall.opt("rawInput") as? JSONObject
    val found = input?.let(::actionOf)
    val rest = input?.let { raw ->
        JSONObject().also { kept -> raw.keys().forEach { key -> if (found?.shown?.contains(key) != true) kept.put(key, raw.opt(key)) } }
    }
    val restShown = rest != null && safePreview(rest)
    val shownInput = if (rest != null && restShown && rest.length() > 0) clipText(jsStringify(rest)) else null
    val action = found?.action
    val content = toolCall.objects("content")
    val contentWhole = !toolCall.has("content") || content.size == toolCall.optJSONArray("content")?.length()
    val previews = content.mapNotNull(::previewPart)
    val images = previews.mapNotNull { it.image }
    val keys = previews.mapNotNull { it.keys }
    val preview = if (previews.isEmpty()) null else PermissionPreview(images.singleOrNull(), keys.singleOrNull())
    val notes = if (contentWhole) notesOf(content.filter { previewPart(it) == null }) else null
    val listed = notes?.let(::scopeList)
    val unshown = (listed ?: emptyList()).map(::scopeParts)
        .filter { (command, workdir) -> reached.none { it.value == command && it.workdir == workdir } }
    val scopes = unshown.map { (command, workdir) ->
        val scope = clipText(command)
        ShownScope(scope, lineCountOf(scope), workdir)
    }
    val clippedNotes = if (!notes.isNullOrEmpty() && listed == null) clipText(notes) else null
    val actionUncut = when (action) {
        is PermissionAction.Command -> action.command.uncut
        is PermissionAction.Diff -> action.lines.uncut
        null -> true
    }
    val place = permissionPlace(toolCall)
    val complete = restShown && (meta?.present("permissionPlace") == null || place != null) &&
        images.size <= 1 && keys.size <= 1 && keys.all(::readable) &&
        (action != null || shownInput != null) &&
        notes != null &&
        reached.all { it.shown.target.uncut && readable(it.value) } &&
        unshown.all { (command, workdir) -> safeBlock(command) && readable(command) && (workdir == null || safePreview(workdir)) } &&
        scopes.all { it.scope.uncut } &&
        shownInput?.uncut != false &&
        clippedNotes?.uncut != false && (clippedNotes == null || readable(notes)) &&
        found?.readable != false &&
        actionUncut
    val faithful = !replaced && tool != null && serverTitle != null && reached.isNotEmpty() && complete && optionNames.all { safePreview(it) }
    val shared = sharedWorkdir(action, reached, unshown)
    val shownAction = if (action is PermissionAction.Command && shared != null) action.copy(workdir = shared) else action
    val actionWorkdir = (shownAction as? PermissionAction.Command)?.workdir
    val shownTargets = reached.filterNot { repeatsAction(it, found?.command, actionWorkdir) }
    return PermissionReview(
        faithful = faithful,
        tool = tool,
        title = titleOf(tool, serverTitle, question(reached, shownTargets.count { it.kind == COMMAND_KIND })),
        place = place,
        targets = shownTargets.map { shownTarget(it, shared) },
        action = shownAction,
        input = shownInput,
        notes = clippedNotes,
        scopes = scopes.map { if (it.workdir != null && it.workdir == shared) it.copy(workdir = null) else it },
        preview = preview,
    )
}
