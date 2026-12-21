package ai.caudra.android

import ai.caudra.android.chat.Todo
import ai.caudra.android.chat.TodoState
import org.json.JSONArray
import org.json.JSONObject

private const val SUMMARY_LIMIT = 48
private const val SUMMARY_CHARS = 80
private const val LIST_LIMIT = 1024
private const val STEP_CHARS = 4096

@ConsistentCopyVisibility
data class TodoProgress internal constructor(
    internal val items: List<Todo>,
    val first: Int,
    val done: Int,
    val total: Int,
    val cancelled: Int,
    val focus: Int?,
) {
    internal val current get() = focus?.let { items.getOrNull(it - first) }
    internal val active get() = takeIf { current != null }

    internal fun window(slots: Int): IntRange {
        val center = (focus ?: first) - first
        var count = slots.coerceIn(1, items.size)
        while (true) {
            val start = (center - (count - 1) / 2).coerceIn(0, items.size - count)
            val ends = (if (first + start > 0) 1 else 0) + (if (first + start + count < total) 1 else 0)
            if (count == 1 || count + ends <= slots) return start until start + count
            count--
        }
    }

    companion object {
        internal fun fromSummary(value: JSONObject?): TodoProgress? {
            val array = value?.optJSONArray("items") ?: return null
            if (array.length() !in 1..SUMMARY_LIMIT) return null
            val total = value.count("total") ?: return null
            val first = value.count("first") ?: return null
            val done = value.count("done") ?: return null
            val cancelled = value.count("cancelled") ?: return null
            if (first > total - array.length() || done > total - cancelled) return null
            val items = parse(array, "text", SUMMARY_CHARS) ?: return null
            val hidden = total - items.size
            val remainingDone = done - items.count { it.state == TodoState.Done }
            val remainingCancelled = cancelled - items.count { it.state == TodoState.Cancelled }
            if (remainingDone !in 0..hidden || remainingCancelled !in 0..(hidden - remainingDone)) return null
            val focus = items.focus()?.plus(first)
            if (!value.isNull("focus") && value.count("focus") != focus) return null
            return TodoProgress(items, first, done, total, cancelled, focus)
        }

        internal fun fromList(items: JSONArray, plan: Boolean = false): TodoProgress? {
            if (items.length() > LIST_LIMIT) return null
            val list = parse(items, "content", STEP_CHARS, plan) ?: return null
            return TodoProgress(list, 0, list.count { it.state == TodoState.Done }, list.size,
                list.count { it.state == TodoState.Cancelled }, list.focus())
        }

        private fun List<Todo>.focus() = indexOfFirst { it.state == TodoState.Active }.takeIf { it >= 0 }
            ?: indexOfFirst { it.state == TodoState.Pending }.takeIf { it >= 0 }

        private fun JSONObject.count(key: String) = (opt(key) as? Int)?.takeIf { it >= 0 }

        private fun parse(array: JSONArray, key: String, limit: Int, plan: Boolean = false): List<Todo>? =
            List(array.length()) { index ->
                val value = array.optJSONObject(index) ?: return null
                val text = value.opt(key) as? String ?: return null
                if (text.isBlank() || text.length > 2 * limit || text.codePointCount(0, text.length) > limit) return null
                val state = when (value.opt("status")) {
                    "in_progress" -> TodoState.Active
                    "pending" -> TodoState.Pending
                    "completed" -> TodoState.Done
                    "cancelled" -> if (plan) return null else TodoState.Cancelled
                    else -> return null
                }
                Todo(text.trim(), state, value.opt("priority") == "high")
            }
    }
}
