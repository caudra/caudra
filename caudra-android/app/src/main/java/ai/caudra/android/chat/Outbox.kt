package ai.caudra.android.chat

import java.io.File
import java.io.IOException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject

private const val MAX_BYTES = 20 * 1024 * 1024
private const val MAX_MESSAGES = 100

internal enum class Delivery { Waiting, Uncertain, Rejected }

internal data class Draft(val text: String = "", val files: List<Attachment> = emptyList()) {
    val sendable get() = text.isNotBlank() || files.isNotEmpty()
}

internal data class PendingPrompt(
    val node: String, val session: String, val title: String, val messageId: String, val promptId: String,
    val text: String, val delivery: Delivery = Delivery.Waiting, val files: List<Attachment> = emptyList(),
) {
    fun encode() = JSONObject().put("node", node).put("session", session).put("title", title)
        .put("messageId", messageId).put("promptId", promptId).put("text", text).put("delivery", delivery.name)
        .put("files", JSONArray(files.map { it.encode() }))

    companion object {
        fun decode(row: JSONObject) = PendingPrompt(
            row.getString("node"), row.getString("session"), row.getString("title"), row.getString("messageId"),
            row.getString("promptId"), row.getString("text"), Delivery.valueOf(row.getString("delivery")),
            if (!row.has("files")) emptyList() else row.getJSONArray("files").let { files ->
                require(files.length() <= MAX_ATTACHMENTS)
                List(files.length()) { Attachment.decode(files.getJSONObject(it)) }
            },
        ).also { entry ->
            if (entry.files.isNotEmpty()) {
                require(entry.files.distinctBy { it.id }.size == entry.files.size && attachmentError(entry.text, entry.files) == null)
            }
        }
    }
}

internal class Outbox(directory: File, server: String, private val io: CoroutineDispatcher = Dispatchers.IO) {
    private val file = File(directory, "outbox-$server.json")
    private val staged = File(directory, "${file.name}.partial")
    private val mutex = Mutex()
    private val mutable = MutableStateFlow<List<PendingPrompt>?>(null)
    val entries = mutable.asStateFlow()
    private var forgotten = false

    suspend fun load() = transact { it }

    suspend fun add(entry: PendingPrompt) = transact { rows ->
        require(rows.size < MAX_MESSAGES && rows.none { it.messageId == entry.messageId })
        rows + entry
    }

    suspend fun replace(entry: PendingPrompt, next: PendingPrompt?) = transact { rows ->
        require(entry in rows)
        rows.mapNotNull { if (it == entry) next else it }
    }

    suspend fun forget() = withContext(io) {
        mutex.withLock {
            forgotten = true
            mutable.value = emptyList()
            staged.delete()
            file.delete()
        }
    }

    private suspend fun transact(change: (List<PendingPrompt>) -> List<PendingPrompt>) = withContext(io) {
        mutex.withLock {
            check(!forgotten)
            val before = mutable.value ?: read()
            val after = change(before)
            if (after != before) write(after)
            mutable.value = after
            after
        }
    }

    private fun read(): List<PendingPrompt> {
        staged.delete()
        if (!file.exists()) return emptyList()
        require(file.length() <= MAX_BYTES)
        val rows = JSONArray(file.readText())
        require(rows.length() <= MAX_MESSAGES)
        return List(rows.length()) { PendingPrompt.decode(rows.getJSONObject(it)) }
    }

    private fun write(rows: List<PendingPrompt>) {
        try {
            staged.outputStream().use { stream ->
                val writer = stream.bufferedWriter()
                writer.write("[")
                rows.forEachIndexed { index, row ->
                    if (index > 0) writer.write(",")
                    writer.write(row.encode().toString())
                }
                writer.write("]")
                writer.flush()
                require(stream.channel.size() <= MAX_BYTES)
                stream.fd.sync()
            }
            if (!staged.renameTo(file)) throw IOException()
        } finally {
            staged.delete()
        }
    }
}
