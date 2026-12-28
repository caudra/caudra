package ai.caudra.android.chat

import ai.caudra.android.key
import ai.caudra.android.network.Session
import android.content.Context
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

internal const val MAX_RECENT = 8
private const val MAX_ROWS = 60
private const val MAX_SAVED_ROWS = 30
private const val MAX_SAVED_CHARS = 64 * 1024

/** How the chats opened last ended, to show while one connects again. [file] never holds what their tools returned. */
internal class RecentChats(private val file: RowFile, private val saves: () -> Boolean, io: CoroutineDispatcher = Dispatchers.IO) {
    private val scope = CoroutineScope(SupervisorJob() + io.limitedParallelism(1))
    private val chats = MutableStateFlow(emptyMap<String, List<Entry>>())
    private val loading = scope.launch {
        val saved = if (saves()) runCatching { decode(file.read()) }.getOrDefault(emptyMap()) else emptyMap()
        chats.update { (saved - it.keys + it).newest() }
    }

    operator fun get(chat: String): List<Entry>? = chats.value[chat]

    suspend fun find(chat: String): List<Entry>? {
        loading.join()
        return get(chat)
    }

    fun keep(chat: String, entries: List<Entry>) {
        val tail = entries.takeLast(MAX_ROWS).map(Entry::withoutBytes)
        chats.update { if (tail.isEmpty()) it - chat else (it - chat + (chat to tail)).newest() }
        save()
    }

    /** Drops the chats that are gone from [listed]. A machine that lists nothing may only be asleep, so its chats stay. */
    fun retain(listed: List<Session>) {
        val rows = listed.mapTo(HashSet()) { it.key }
        val nodes = listed.map { it.node }.toSet()
        scope.launch {
            val before = chats.value
            chats.update { all -> all.filterKeys { it in rows || it.substringBefore('/') !in nodes } }
            if (chats.value.size < before.size) save()
        }
    }

    /** Writes the chats, or removes the file once nothing may be saved. */
    fun save() {
        scope.launch {
            synchronized(file) {
                if (!isActive) return@launch
                runCatching { if (saves()) file.write(encode(chats.value)) else file.erase() }
            }
        }
    }

    fun forget() {
        scope.cancel()
        chats.value = emptyMap()
        synchronized(file) { file.erase() }
    }

    companion object {
        private val open = mutableMapOf<String, RecentChats>()

        @Synchronized fun of(context: Context, server: String, saves: () -> Boolean) = open.getOrPut(server) { RecentChats(file(context, server), saves) }

        @Synchronized fun forget(context: Context, server: String) {
            open.remove(server)?.forget() ?: file(context, server).erase()
        }

        private fun file(context: Context, server: String) = SealedRows(context.applicationContext, "chats-$server.v1")
    }
}

private fun Map<String, List<Entry>>.newest() = if (size <= MAX_RECENT) this else entries.drop(size - MAX_RECENT).associate { it.toPair() }

private fun Entry.withoutBytes(): Entry = if (this is Message && sent != null && sent.files.any { it.media is ToolImage.Inline })
    copy(sent = sent.copy(files = sent.files.map { if (it.media is ToolImage.Inline) it.copy(media = null) else it })) else this

private fun encode(chats: Map<String, List<Entry>>) = JSONArray(chats.map { (chat, entries) ->
    var room = MAX_SAVED_CHARS
    val rows = entries.takeLast(MAX_SAVED_ROWS).asReversed().map(::encode).takeWhile { row ->
        room -= row.toString().length
        room >= 0
    }
    JSONObject().put("chat", chat).put("rows", JSONArray(rows.asReversed()))
})

private fun decode(chats: JSONArray): Map<String, List<Entry>> = List(chats.length(), chats::getJSONObject).associate { chat ->
    val rows = chat.getJSONArray("rows")
    chat.getString("chat") to List(rows.length()) { decode(rows.getJSONObject(it)) }
}

private fun encode(entry: Entry): JSONObject = when (entry) {
    is Message -> JSONObject().put("role", entry.role.name).put("text", entry.text).putOpt("sent", entry.sent?.let(::encode))
    is Compaction -> JSONObject().put("complete", entry.complete)
    is Notices -> JSONObject().put("notices", JSONArray(entry.items.map {
        JSONObject().put("text", it.text).put("tone", it.tone.name).put("observation", it.observation)
    }))
    is ToolCall -> encode(entry)
}.put("key", entry.key)

private fun decode(row: JSONObject): Entry {
    val key = row.getString("key")
    return when {
        row.has("role") -> Message(key, Role.valueOf(row.getString("role")), row.getString("text"), row.optJSONObject("sent")?.let(::decodeSent))
        row.has("notices") -> Notices(key, row.objects("notices").map {
            SystemNotice(it.getString("text"), NoticeTone.valueOf(it.getString("tone")), it.getBoolean("observation"))
        })
        row.has("title") -> decodeCall(key, row)
        else -> Compaction(key, row.getBoolean("complete"))
    }
}

private fun encode(sent: SentContent) = JSONObject().put("text", sent.text).put("more", sent.more).put("files", JSONArray(sent.files.map { file ->
    val stored = file.media as? ToolImage.Stored
    JSONObject().put("kind", file.kind.name).putOpt("name", file.name).putOpt("pages", file.pages).putOpt("hash", stored?.hash).putOpt("size", stored?.size)
}))

private fun decodeSent(sent: JSONObject) = SentContent(sent.getString("text"), sent.objects("files").map { file ->
    SentFile(FileKind.valueOf(file.getString("kind")), file.text("name"), file.text("hash")?.let { ToolImage.Stored(it, file.getInt("size")) },
        pages = file.opt("pages") as? Int)
}, sent.getBoolean("more"))

private fun encode(call: ToolCall): JSONObject {
    val summary = call.summary()
    return JSONObject().put("title", call.title).put("kind", call.kind).put("status", call.status.name).putOpt("tool", call.tool)
        .putOpt("family", call.hints?.family).put("command", call.shell && call.script != null)
        .putOpt("verb", summary.verb).put("target", summary.target).put("state", summary.state).put("tone", summary.tone.name)
        .putOpt("added", summary.added).putOpt("removed", summary.removed)
}

private fun decodeCall(key: String, row: JSONObject): ToolCall {
    val target = row.getString("target")
    val summary = ToolSummary(row.text("verb"), target, row.getString("state"), ToolTone.valueOf(row.getString("tone")), row.opt("added") as? Int, row.opt("removed") as? Int)
    return ToolCall(key, row.getString("title"), row.getString("kind"), ToolStatus.valueOf(row.getString("status")), tool = row.text("tool"),
        hints = row.text("family")?.let { CardHints(null, null, false, it) }, script = target.takeIf { row.getBoolean("command") }, body = ToolBody.Folded(summary))
}
