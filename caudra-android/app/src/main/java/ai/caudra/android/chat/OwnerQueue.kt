package ai.caudra.android.chat

import org.json.JSONObject

internal const val QUEUE_PREFIX = "_caudra/queue/"
internal const val QUEUE_CHANGED = "${QUEUE_PREFIX}changed"
internal const val QUEUE_STALE = "The queue changed. Check the latest prompts before trying again."
internal const val QUEUE_UNKNOWN = "Check the queue and conversation before trying again. The computer didn’t confirm the change."
internal const val QUEUE_TIMEOUT = 15_000L
private const val MAX_ITEMS = 1024
private const val MAX_SUMMARY = 4096
private val ATTACHMENT_KEYS = listOf("images", "documents", "commits", "mentions")

internal enum class Lane(val wire: String, val label: String) {
    Replacing("interrupt", "Replacing"), Guide("steer", "Guide"), Next("queue", "Up next"), Compact("compact", "Up next"),
    Held("held", "Held until sent"), Submitted("submitted", "Submitted"),
}

internal enum class QueueAction(val label: String, val method: String) {
    Edit("Edit", "edit"), Up("Move up", "move"), Down("Move down", "move"), Guide("Move to Guide", "admission"),
    Next("Move to Up next", "admission"), Replace("Replace current run", "admission"), Send("Send now", "send"), Delete("Delete", "remove"),
}

internal data class WaitingPrompt(
    val id: Long,
    val messageId: String?,
    val lane: Lane,
    val summary: String,
    val controller: String?,
    val mode: String?,
    val editing: Boolean,
    val plain: Boolean,
)

internal data class OwnerQueue(
    val revision: Long,
    val items: List<WaitingPrompt>,
    val together: Boolean,
    val features: List<String>,
) {
    val waiting = items.filterNot { it.lane == Lane.Submitted }.sortedBy {
        if (it.lane == Lane.Compact) Lane.Next.ordinal else it.lane.ordinal
    }

    fun actions(item: WaitingPrompt, mode: String?): List<QueueAction> = buildList {
        val at = items.indexOf(item)
        if (at < 0 || item.editing || item.lane == Lane.Submitted) return@buildList
        val movable = item.lane == Lane.Next || item.lane == Lane.Guide
        val canStart = item.mode != "plan" || mode == "plan"
        if (item.lane == Lane.Held && canStart && "queue/send" in features) add(QueueAction.Send)
        if ((movable || item.lane == Lane.Held) && item.plain && "queue/content" in features) add(QueueAction.Edit)
        if (movable) {
            fun neighbor(range: IntProgression) = range.asSequence().map { items[it] }.firstOrNull { it.lane == Lane.Compact || it.lane == item.lane }
                ?.let { it.lane == item.lane && !it.editing } == true
            if (neighbor(at - 1 downTo 0)) add(QueueAction.Up)
            if (neighbor(at + 1..items.lastIndex)) add(QueueAction.Down)
            add(if (item.lane == Lane.Next) QueueAction.Guide else QueueAction.Next)
            if (canStart && "queue/replace" in features) add(QueueAction.Replace)
        }
        add(QueueAction.Delete)
    }

    companion object {
        fun parse(value: JSONObject, features: List<String>): OwnerQueue? {
            val revision = value.count("revision") ?: return null
            val together = when (value.text("delivery")) {
                "batch" -> true
                "separate" -> false
                else -> return null
            }
            val raw = value.optJSONArray("items") ?: return null
            if (raw.length() > MAX_ITEMS) return null
            val ids = HashSet<Long>()
            val items = List(raw.length()) { index ->
                val row = raw.optJSONObject(index) ?: return null
                val id = row.count("id")?.takeIf(ids::add) ?: return null
                val lane = Lane.entries.find { it.wire == row.text("lane") } ?: return null
                val summary = row.text("summary")?.takeIf { it.length <= MAX_SUMMARY } ?: return null
                val sender = if (row.isNull("controller")) null else row.optJSONObject("controller")?.text("label") ?: return null
                val mode = if (row.isNull("mode")) null else row.text("mode")?.takeIf { it == "build" || it == "plan" } ?: return null
                val editing = row.opt("editing") as? Boolean ?: return null
                val attachments = row.optJSONObject("attachments")
                val plain = ATTACHMENT_KEYS.all { attachments?.count(it) == 0L }
                WaitingPrompt(id, row.text("messageId"), lane, summary, sender, mode, editing, plain)
            }
            return OwnerQueue(revision, items, together, features)
        }
    }
}

private fun JSONObject.count(key: String): Long? = when (val value = opt(key)) {
    is Long -> value
    is Int -> value.toLong()
    else -> null
}?.takeIf { it >= 0 }

internal fun QueueAction.params(session: String, revision: Long, item: WaitingPrompt, text: String): JSONObject =
    JSONObject().put("sessionId", session).put("expectedRevision", revision).put("id", item.id).apply {
        when (this@params) {
            QueueAction.Up, QueueAction.Down -> put("up", this@params == QueueAction.Up)
            QueueAction.Edit -> put("prompt", promptBlocks(text, emptyList()))
            QueueAction.Guide -> put("admission", Lane.Guide.wire)
            QueueAction.Next -> put("admission", Lane.Next.wire)
            QueueAction.Replace -> put("admission", Lane.Replacing.wire)
            else -> Unit
        }
    }
