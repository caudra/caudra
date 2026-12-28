package ai.caudra.android.chat

import ai.caudra.android.TodoProgress
import ai.caudra.android.spaces.SpaceBlock
import java.net.URLDecoder
import java.util.TreeMap
import org.json.JSONObject

private const val USER_CHUNK = "user_message_chunk"
internal const val AGENT_CHUNK = "agent_message_chunk"
internal const val THOUGHT_CHUNK = "agent_thought_chunk"
internal const val TOOL_CALL = "tool_call"
private const val TOOL_CALL_UPDATE = "tool_call_update"
private const val SESSION_INFO = "session_info_update"
private const val PLAN = "plan"
private const val TODO_LIST = "TodoList"
private const val BATCH = "Batch"
private const val SUCCESS = "Success"
internal const val CANCELLED = "cancelled"
private const val STOPPED = "Stopped."
private const val TURN_NOTICE = "turn:"
internal const val DELIVERY_NOTICE = "delivery:"
private val ANSWERS = setOf(AGENT_CHUNK, THOUGHT_CHUNK, TOOL_CALL)
internal const val TOOL_KEY_PREFIX = "tool:"
private const val DEFAULT_TOOL_TITLE = "Tool call"
private const val DEFAULT_TOOL_KIND = "other"
private const val OUTPUT_LIMIT = 8192
private const val DEFERRED_OUTPUT = "Large output"
private const val LABEL_LIMIT = 128
private const val LABEL_COUNT = 8
private const val MAX_INLINE_CHARS = 16 * 1024 * 1024
private const val MORE_ATTACHMENTS = "More attachments…"
private val ATTACHED_TEXT = Regex("""(?m)^--- attachment:[A-Za-z0-9_-]+/([^\r\n]+) ---\n""")

internal enum class Role(val prefix: String) { User("user"), Agent("agent"), Thought("thought") }

internal enum class ToolStatus {
    Pending, Running, Done, Failed;

    companion object {
        fun of(wire: String?): ToolStatus? = when (wire) {
            "pending" -> Pending
            "in_progress" -> Running
            "completed" -> Done
            "failed" -> Failed
            else -> null
        }
    }
}

internal sealed interface Entry {
    val key: String
}

internal data class Message(override val key: String, val role: Role, val text: String, val sent: SentContent? = null) : Entry

internal data class Compaction(override val key: String, val complete: Boolean = true) : Entry

internal data class ToolCall(
    override val key: String,
    val title: String,
    val kind: String,
    val status: ToolStatus,
    val output: String? = null,
    val deferred: OutputRef? = null,
    val input: String? = null,
    val previewOnly: Boolean = false,
    val tool: String? = null,
    val hints: CardHints? = null,
    val stage: String? = null,
    val outcome: String? = null,
    val annotation: String? = null,
    val durationMs: Long? = null,
    val script: String? = null,
    val body: ToolBody? = null,
    val scriptPreview: Boolean = false,
    val liveLines: Int? = null,
    val refusals: List<SpaceBlock> = emptyList(),
    val media: List<ShownMedia> = emptyList(),
) : Entry

internal fun blockText(block: JSONObject?): String = when (block?.text("type")) {
    "text" -> block.text("text").orEmpty()
    "resource_link" -> block.text("name") ?: block.text("uri").orEmpty()
    else -> ""
}

private fun decodedName(encoded: String): String? {
    if (encoded.length > LABEL_LIMIT * 9) return null
    return try {
        URLDecoder.decode(encoded.replace("+", "%2B"), "UTF-8")
    } catch (_: IllegalArgumentException) {
        null
    }
}

internal fun attachmentName(resource: JSONObject): String? = resource.text("name")
    ?: resource.text("uri")?.takeIf { it.startsWith("attachment:") }?.substringAfterLast('/', "")?.let(::decodedName)

/** A prompt's own text, and the name and text of each file attached inside it. */
internal fun attachedTexts(body: String): Pair<String, Sequence<Pair<String?, String>>> {
    val first = ATTACHED_TEXT.find(body) ?: return body to emptySequence()
    return body.substring(0, first.range.first).removeSuffix("\n") to generateSequence(first) { it.next() }.map { heading ->
        val start = heading.range.last + 1
        val next = heading.next()
        decodedName(heading.groupValues[1]) to if (next == null) body.substring(start) else body.substring(start, next.range.first).removeSuffix("\n")
    }
}

private fun resourceFile(block: JSONObject): SentFile {
    val resource = block.optJSONObject("resource") ?: block
    val name = attachmentName(resource)
    val text = resource.text("text")
    return when {
        resource.text("mimeType") == PDF_TYPE -> SentFile(FileKind.Pdf, fileName(name), inlinePdf(resource.text("blob")))
        text != null -> textFile(name, text)
        else -> SentFile(FileKind.Other, fileName(name))
    }
}

private fun imageFile(block: JSONObject): SentFile {
    val stored = block.optJSONObject("_meta")?.optJSONObject("caudra")?.optJSONObject("media")
    return SentFile(FileKind.Image, media = if (stored != null) storedImage(stored) else inlineImage(block.text("mimeType"), block.text("data")))
}

private fun documentFile(document: JSONObject) = SentFile(FileKind.Pdf, fileName(document.text("filename")),
    document.optJSONObject("stored")?.let(::storedPdf), pages = (document.opt("page_count") as? Int)?.takeIf { it > 0 })

private class Prompt(private var text: String = "", sent: List<SentFile>? = null) {
    private var files = sent.orEmpty().take(LABEL_COUNT + 1)
    private var documents = emptyList<SentFile>()
    private var awaitingText = sent != null
    private var awaitingFiles = sent != null
    val unconfirmed get() = awaitingText && awaitingFiles && documents.isEmpty()
    val inlineChars get() = files.sumOf { (it.media as? ToolImage.Inline)?.data?.length ?: it.text?.length ?: 0 }

    fun apply(update: JSONObject) {
        val block = update.optJSONObject("content")
        when (block?.text("type")) {
            "text" -> block.text("text")?.takeIf { it.isNotEmpty() }?.let(::append)
            "image" -> add { imageFile(block) }
            "resource", "resource_link" -> add { resourceFile(block) }
        }
        val pdfs = update.optJSONObject("_meta")?.optJSONObject("caudra")?.optJSONArray("documents") ?: return
        documents = (0 until minOf(pdfs.length(), LABEL_COUNT + 1)).mapNotNull { pdfs.optJSONObject(it)?.let(::documentFile) }
        if (documents.isNotEmpty()) files = files.filterNot { it.kind == FileKind.Pdf }
    }

    fun dropInline() {
        files = files.map { if (it.media is ToolImage.Inline || it.text != null) it.copy(media = null, text = null) else it }
    }

    private fun add(read: () -> SentFile) {
        if (awaitingFiles) files = emptyList()
        awaitingFiles = false
        if (files.size > LABEL_COUNT) return
        val file = read()
        if (file.kind != FileKind.Pdf || documents.isEmpty()) files = files + file
    }

    private fun append(body: String) {
        if (awaitingText) text = ""
        awaitingText = false
        val (own, attached) = attachedTexts(body)
        text += own
        for ((name, content) in attached) {
            if (files.size > LABEL_COUNT) break
            add { textFile(name, content) }
        }
    }

    fun message(key: String): Message? {
        val shown = files + documents
        if (shown.isEmpty()) return if (text.isEmpty()) null else Message(key, Role.User, text)
        val sent = SentContent(text, shown.take(LABEL_COUNT), shown.size > LABEL_COUNT)
        val labelled = buildString {
            append(text)
            for (file in sent.files) {
                if (isNotEmpty()) appendLine()
                append(file.label)
            }
            if (sent.more) appendLine().append(MORE_ATTACHMENTS)
        }
        return Message(key, Role.User, labelled, sent)
    }
}

private fun String.boundedOutput(): String = if (length <= OUTPUT_LIMIT) this else cut(this, OUTPUT_LIMIT - 2) + "\n…"

private fun rawResult(update: JSONObject): JSONObject? = when (val raw = update.opt("rawOutput")) {
    is String -> JSONObject().put("Plain", JSONObject().put("text", raw))
    is JSONObject -> JSONObject().put("Shell", JSONObject().put("stdout", raw.opt("stdout")).put("stderr", raw.opt("stderr"))
        .put("exit_code", raw.opt("exitCode")))
    else -> null
}

private fun toolOutput(update: JSONObject, output: JSONObject?): String? {
    if (output?.optBoolean("deferred") == true) return DEFERRED_OUTPUT
    val body = output?.let { it.optJSONObject(it.keys().asSequence().firstOrNull() ?: return@let null) }
    val text = body?.text("model_text") ?: body?.text("text") ?: update.text("rawOutput")
        ?: body?.text("summary") ?: body?.text("result") ?: body?.text("stdout")
        ?: body?.optJSONArray("lines")?.let { lines ->
            buildString {
                for (i in 0 until lines.length()) {
                    val line = lines.opt(i) as? String ?: break
                    if (i > 0) appendLine()
                    append(line.take(OUTPUT_LIMIT + 1 - length))
                    if (length > OUTPUT_LIMIT) break
                }
            }
        }
        ?: blockText(update.optJSONArray("content")?.optJSONObject(0)?.optJSONObject("content"))
    return text.takeIf { it.isNotBlank() }
}

private fun committed(entry: JSONObject?): TodoProgress? = entry?.takeIf { it.text("status") == SUCCESS }
    ?.optJSONObject("output")?.optJSONArray(TODO_LIST)?.let { TodoProgress.fromList(it) }

private fun batchList(batch: JSONObject?): TodoProgress? {
    val entries = batch?.optJSONArray("entries") ?: return null
    for (index in entries.length() - 1 downTo 0) committed(entries.optJSONObject(index))?.let { return it }
    return null
}

private class Ending(val keys: Set<String>, val prompt: String?, val notices: List<Entry>)

internal class Transcript(private val page: String = "", private val stored: Boolean = true, private val now: () -> Long = ::monotonicMs) {
    private val entries = ArrayList<Entry>()
    private val positions = HashMap<String, Int>()
    private val prompts = HashMap<String, Prompt>()
    private val inline = LinkedHashMap<String, Int>()
    private var imageEcho: ToolImage.Stored? = null
    private var minted = 0
    private val writers = HashMap<String, TodoProgress?>()
    private val batchWrites = HashMap<String, TreeMap<Int, TodoProgress>>()
    private var latest: String? = null
    private var plan: TodoProgress? = null
    private var compacting: String? = null
    private var ending: Ending? = null

    var title: String? = null
        private set

    var changed = false
        private set

    var prefill: Prefill? = null
        private set

    var wait: RequestWait? = null
        private set

    fun rows(): List<Entry> {
        changed = false
        return entries.toList()
    }

    fun snapshot(): List<Entry> = rows().stacked()

    fun progress(complete: Boolean): TodoProgress? = latest?.let(writers::get) ?: plan.takeIf { complete }

    fun clear() {
        entries.clear()
        positions.clear()
        prompts.clear()
        inline.clear()
        writers.clear()
        batchWrites.clear()
        latest = null
        plan = null
        compacting = null
        imageEcho = null
        prefill = null
        wait = null
        title = null
        changed = true
    }

    /** Clears the page for its server to replay, holding on to what only this page heard at its end. */
    fun reload() {
        if (ending == null) {
            val told = entries.takeLastWhile { it is Notices }.filter { it.key.startsWith(TURN_NOTICE) || it.key.startsWith(DELIVERY_NOTICE) }
            ending = Ending(positions.keys.toSet(), lastPrompt(), told)
        }
        clear()
    }

    /** Puts back what [reload] held, unless the conversation moved on or lost its end since. */
    fun reloaded() {
        val held = ending ?: return
        ending = null
        if ((lastPrompt() ?: held.prompt) != held.prompt || entries.lastOrNull { it !is Notices }?.key !in held.keys) return
        held.notices.filterNot { it.key in positions }.forEach(::put)
    }

    private fun lastPrompt() = entries.lastOrNull { it is Message && it.role == Role.User }?.key

    fun prepend(earlier: Transcript) {
        val prefix = earlier.entries.filterNot { positions.containsKey(it.key) }
        if (prefix.isNotEmpty()) {
            val newer = inline.toMap()
            inline.clear()
            inline.putAll(earlier.inline.filterKeys { it !in positions })
            inline.putAll(newer)
            entries.addAll(0, prefix)
            earlier.prompts.forEach { (key, prompt) -> prompts.putIfAbsent(key, prompt) }
            entries.forEachIndexed { index, entry -> positions[entry.key] = index }
            changed = true
            trimInline()
        }
        earlier.writers.forEach { (key, list) -> if (key !in writers) writers[key] = list }
        if (earlier.latest != null) latest = newestWriter()
        if (plan == null) plan = earlier.plan
    }

    fun sent(messageId: String, text: String, files: List<SentFile> = emptyList()) {
        wait = null
        showPrompt("${Role.User.prefix}:$messageId", Prompt(text, files))
    }

    fun withdraw(messageId: String) {
        val key = "${Role.User.prefix}:$messageId"
        if (prompts[key]?.unconfirmed == true) {
            prompts.remove(key)
            inline.remove(key)
            remove { it.key == key }
        }
    }

    /** Drops the prompt [messageId] and everything after it. False where this page never held the prompt. */
    fun rewound(messageId: String): Boolean {
        val position = positions["${Role.User.prefix}:$messageId"] ?: return false
        val dropped = entries.drop(position).mapTo(HashSet()) { it.key }
        for (held in listOf(prompts, inline, writers, batchWrites)) held.keys -= dropped
        remove { it.key in dropped }
        latest = newestWriter()
        plan = null
        compacting = null
        imageEcho = null
        prefill = null
        wait = null
        return true
    }

    fun cancelOpenCalls() {
        for ((position, entry) in entries.withIndex()) {
            if (entry !is ToolCall || entry.status == ToolStatus.Done || entry.status == ToolStatus.Failed) continue
            replace(position, entry.copy(status = ToolStatus.Failed, outcome = CANCELLED, stage = null, body = entry.body.cancelled()))
        }
    }

    fun notice(key: String, text: String, tone: NoticeTone = NoticeTone.Info, observation: Boolean = false, refusal: SpaceBlock? = null) {
        if (text.isBlank()) return
        val notice = Notices(key, listOf(SystemNotice(text, tone, observation, refusal)))
        val position = positions[key]
        if (position == null) put(notice) else replace(position, notice)
    }

    fun turnEnded(promptId: String?, stopReason: String?, error: String?, refusal: SpaceBlock? = null) {
        compacting?.let { open -> remove { it.key == open } }
        compacting = null
        val key = "$TURN_NOTICE${promptId ?: "$page${minted++}"}"
        if (error != null) notice(key, error, NoticeTone.Error, refusal = refusal)
        else if (stopReason == CANCELLED) notice(key, STOPPED)
    }

    private fun remove(matches: (Entry) -> Boolean) {
        if (!entries.removeAll(matches)) return
        positions.clear()
        entries.forEachIndexed { index, entry -> positions[entry.key] = index }
        changed = true
    }

    fun apply(update: JSONObject) {
        val echo = imageEcho
        imageEcho = null
        if (update.text("sessionUpdate") in ANSWERS) {
            prefill = null
            wait = null
        }
        when (update.text("sessionUpdate")) {
            USER_CHUNK -> user(update, echo)
            AGENT_CHUNK -> chunk(Role.Agent, update)
            THOUGHT_CHUNK -> chunk(Role.Thought, update)
            TOOL_CALL, TOOL_CALL_UPDATE -> tool(update)
            SESSION_INFO -> update.text("title")?.let { title = it }
            PLAN -> update.optJSONArray("entries")?.let { TodoProgress.fromList(it, plan = true) }?.let { plan = it }
            "compaction_update" -> if (update.optJSONObject("_meta")?.optJSONObject("caudra")?.opt("transcriptSeam") == true) {
                val key = "compaction:${update.text("compactionId") ?: return}"
                if (key !in positions) put(Compaction(key))
            }
        }
    }

    fun event(params: JSONObject) {
        val event = params.optJSONObject("event") ?: return
        when (event.text("type")) {
            PROMPT_PROGRESS -> prefill = prefill.after(event, now())
            REQUEST_WAIT, RETRY -> {
                wait = requestWait(event, now())
                if ((wait as? RequestWait.Provider)?.accepted != true) prefill = null
            }
            NOTICE -> {
                val id = event.text("slot") ?: params.text("eventId") ?: "$page${minted++}"
                notice("$NOTICE:$id", event.text("text").orEmpty(), NoticeTone.of(event.text("tone")), event.optBoolean("observation"))
            }
            "compacting" -> if (compacting == null) {
                val key = "compaction#$page${minted++}"
                compacting = key
                put(Compaction(key, complete = false))
            }
            "compaction_done" -> {
                compacting?.let { replace(positions.getValue(it), Compaction(it)) }
                compacting = null
            }
            "batch_progress", "code_progress" -> {
                var id = event.text("id") ?: return
                val path = ArrayDeque<Int>()
                while (TOOL_KEY_PREFIX + id !in positions) {
                    if (path.size >= MAX_DEPTH || ':' !in id) return
                    path.addFirst(id.substringAfterLast(':').toIntOrNull() ?: return)
                    id = id.substringBeforeLast(':')
                }
                val position = positions.getValue(TOOL_KEY_PREFIX + id)
                val call = entries[position] as ToolCall
                if (call.status == ToolStatus.Done || call.status == ToolStatus.Failed) return
                val body = call.body.progress(event, path) ?: return
                replace(position, call.copy(body = body))
                val index = event.opt("index") as? Int
                val list = if (event.text("type") == "batch_progress") committed(event.optJSONObject("entry")) else null
                if (path.isEmpty() && index != null && list != null) {
                    val written = batchWrites.getOrPut(call.key) { TreeMap() }
                    written[index] = list
                    write(call.key, written.lastEntry().value)
                }
            }
            "stream_reset" -> {
                val id = event.text("messageId") ?: return
                val agent = "${Role.Agent.prefix}:$id"
                val thought = "${Role.Thought.prefix}:$id"
                remove { it.key == agent || it.key == thought }
            }
            "shellOutput" -> {
                val id = event.text("toolCallId") ?: return
                val position = positions[TOOL_KEY_PREFIX + id] ?: return
                val call = entries[position] as ToolCall
                if (call.status == ToolStatus.Done || call.status == ToolStatus.Failed) return
                val tail = event.text("tail")?.takeIf { it.isNotBlank() } ?: return
                val output = if (tail.length <= OUTPUT_LIMIT) tail else "…\n" + tail.takeLast(OUTPUT_LIMIT - 2)
                replace(position, call.copy(output = output, previewOnly = true, liveLines = event.optInt("lines").takeIf { it > 0 }))
            }
        }
    }

    private fun user(update: JSONObject, echo: ToolImage.Stored?) {
        val id = update.text("messageId")?.takeIf { it.isNotEmpty() }
        val key = if (id == null) "${Role.User.prefix}#$page${minted++}" else "${Role.User.prefix}:$id"
        if (echo != null && id != null && key !in prompts) {
            val block = update.optJSONObject("content")
            if (block?.text("type") == "image" && block.text("data") == "" &&
                block.optJSONObject("_meta")?.optJSONObject("caudra")?.optJSONObject("media")?.let(::storedImage) == echo) return
        }
        val prompt = prompts[key] ?: Prompt()
        prompt.apply(update)
        showPrompt(key, prompt)
    }

    private fun showPrompt(key: String, prompt: Prompt) {
        val message = prompt.message(key) ?: return
        prompts[key] = prompt
        val position = positions[key]
        if (position == null) put(message) else replace(position, message)
        val chars = prompt.inlineChars
        if (chars == 0) inline.remove(key) else inline[key] = chars
        trimInline()
    }

    private fun trimInline() {
        while (inline.values.sum() > MAX_INLINE_CHARS) {
            val key = inline.keys.first()
            inline.remove(key)
            val position = positions.getValue(key)
            val call = entries[position] as? ToolCall
            if (call != null) replace(position, call.copy(body = (call.body as? ToolBody.Media)?.copy(image = null)))
            else prompts.getValue(key).apply { dropInline() }.message(key)?.let { replace(position, it) }
        }
    }

    private fun chunk(role: Role, update: JSONObject) {
        val text = blockText(update.optJSONObject("content"))
        if (text.isEmpty()) return
        val messageId = update.text("messageId")?.takeIf { it.isNotEmpty() }
        val key = when {
            messageId != null -> "${role.prefix}:$messageId"
            else -> (entries.lastOrNull() as? Message)?.takeIf { it.role == role }?.key ?: "${role.prefix}#$page${minted++}"
        }
        val position = positions[key]
        val existing = position?.let { entries[it] } as? Message
        if (position == null || existing == null) put(Message(key, role, text))
        else replace(position, existing.copy(text = existing.text + text))
    }

    private fun tool(update: JSONObject) {
        val id = update.text("toolCallId") ?: return
        val key = TOOL_KEY_PREFIX + id
        val position = positions[key]
        val previous = position?.let { entries[it] } as? ToolCall
        val meta = update.optJSONObject("_meta")?.optJSONObject("caudra")
        val restarted = previous != null && (previous.outcome == CANCELLED && update.text("sessionUpdate") == TOOL_CALL ||
            meta?.opt("provenance") === JSONObject.NULL || meta?.opt("abandoned") === JSONObject.NULL || meta?.opt("outcome") === JSONObject.NULL)
        val existing = previous.takeUnless { restarted }
        val sent = meta?.optJSONObject("output")
        val structured = when {
            stored || sent?.opt("deferred") != true -> sent
            existing?.body is ToolBody.Calls || existing?.body is ToolBody.Snippet -> null
            else -> rawResult(update)
        }
        val documents = meta?.optJSONArray("documents")
        val output = toolOutput(update, structured)
        val arguments = update.opt("rawInput") as? JSONObject
        val hints = meta?.optJSONObject("card")?.let(CardHints::parse) ?: previous?.hints
        val preview = meta?.optJSONObject("preview")
        val status = ToolStatus.of(update.text("status")) ?: existing?.status ?: ToolStatus.Pending
        val source = arguments?.text("command") ?: arguments?.text("code")
        val fragment = preview?.text("body")?.takeIf { hints?.script == true && !preview.has("deferred") }
        val script = when {
            source != null -> scriptText(source)
            fragment == null || status != ToolStatus.Pending -> null
            existing?.script == null -> scriptText(fragment)
            existing.scriptPreview && existing.script.length <= MAX_SCRIPT_CHARS -> scriptText(existing.script + fragment)
            else -> null
        }
        fun carried(name: String, previous: String?) = if (meta?.has(name) == true) meta.text(name) else previous
        val call = ToolCall(
            key = key,
            title = update.text("title")?.takeIf { it.isNotBlank() } ?: preview?.text("preview")?.takeIf { it.isNotBlank() }
                ?: existing?.title ?: DEFAULT_TOOL_TITLE,
            kind = update.text("kind") ?: previous?.kind ?: DEFAULT_TOOL_KIND,
            status = status,
            output = output?.boundedOutput() ?: existing?.output,
            previewOnly = if (output == null) existing?.previewOnly == true else
                output.length > OUTPUT_LIMIT || structured?.optBoolean("deferred") == true,
            deferred = if (structured != null) OutputRef.parse(id, structured) else existing?.deferred.takeIf { output == null },
            input = if (update.has("rawInput")) update.opt("rawInput")?.takeUnless { it == JSONObject.NULL }
                ?.toString()?.takeIf { it.length <= OUTPUT_LIMIT } else existing?.input,
            tool = meta?.text("toolName") ?: previous?.tool,
            hints = hints,
            stage = carried("stage", existing?.stage),
            outcome = carried("outcome", existing?.outcome),
            annotation = carried("annotation", existing?.annotation),
            durationMs = (meta?.opt("durationMs") as? Number)?.toLong() ?: existing?.durationMs,
            script = script ?: existing?.script,
            scriptPreview = if (script == null) existing?.scriptPreview == true else script != source,
            liveLines = existing?.liveLines.takeIf { output == null && structured == null },
            body = when {
                structured == null -> preview?.let(::previewBody) ?: contentBody(update.optJSONArray("content")) ?: existing?.body
                structured.opt("deferred") == true -> null
                else -> toolBody(structured)
            },
            refusals = if (structured != null) outputRefusals(structured) else existing?.refusals.orEmpty(),
            media = if (structured != null || documents != null) toolMedia(structured, documents) else existing?.media.orEmpty(),
        )
        if (position == null) put(call) else replace(position, call)
        val chars = ((call.body as? ToolBody.Media)?.image as? ToolImage.Inline)?.data?.length
        if (chars == null) inline.remove(key) else inline[key] = chars
        trimInline()
        if (call.status == ToolStatus.Done && structured?.has("Image") == true) {
            imageEcho = (call.body as? ToolBody.Media)?.image as? ToolImage.Stored
        }
        when {
            structured == null -> Unit
            structured.has(TODO_LIST) -> write(key, structured.optJSONArray(TODO_LIST)
                ?.takeIf { call.status == ToolStatus.Done && call.outcome != CANCELLED && meta?.text("provenance") != "abandoned" }
                ?.let { TodoProgress.fromList(it) })
            structured.has(BATCH) -> {
                batchWrites.remove(key)
                write(key, batchList(structured.optJSONObject(BATCH)))
            }
        }
    }

    private fun write(key: String, list: TodoProgress?) {
        writers[key] = list
        val newest = latest
        latest = when {
            list == null -> if (newest == key) newestWriter() else newest
            newest == null || positions.getValue(key) >= positions.getValue(newest) -> key
            else -> newest
        }
    }

    private fun newestWriter(): String? =
        writers.entries.filter { it.value != null }.maxByOrNull { positions.getValue(it.key) }?.key

    private fun put(entry: Entry) {
        positions[entry.key] = entries.size
        entries += entry
        changed = true
    }

    private fun replace(position: Int, entry: Entry) {
        entries[position] = entry
        changed = true
    }
}
