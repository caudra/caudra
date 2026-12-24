package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject

internal const val CHILD_WORK_CAPABILITY = "caudra/childWork"
internal const val CHILD_SESSIONS_CAPABILITY = "caudra/childSessions"
internal const val SUBAGENT_SPAWNED = "_caudra/subagent/spawned"
internal const val SUBAGENT_PROGRESS = "_caudra/subagent/progress"
internal const val SUBAGENT_FINISHED = "_caudra/subagent/finished"
internal const val SUBAGENT_CANCEL = "_caudra/subagent/cancel"
internal const val TASK_LIST = "_caudra/task/list"
internal const val TASK_TRANSCRIPT = "_caudra/task/transcript"
internal const val TASK_GUIDE = "_caudra/task/guide"
internal const val GUIDE_FEATURE = "task/guide"
internal const val LIST_FEATURE = "task/list"
internal const val TAIL_FEATURE = "task/transcript/tail"
internal const val TASK_SAVED = "task_transcript_saved"
internal const val GUIDANCE_QUEUED = "task_guidance_queued"
internal const val MAX_GUIDANCE_BYTES = 128 * 1024
internal const val MAX_HAVE_IDS = 256
internal const val MAX_HAVE_ID_BYTES = 256
internal const val PAGE_MESSAGES = 50
internal const val CHILD_LABEL_LIMIT = 256
internal const val TEXT_LIMIT = 1024
internal const val RESULT_LIMIT = 8192
internal val SUBAGENT_METHODS = setOf(SUBAGENT_SPAWNED, SUBAGENT_PROGRESS, SUBAGENT_FINISHED)
private const val CHILD_SEPARATOR = '/'
private const val AGENT_KIND = "agent"
private const val MAIN_OWNER = "main"
private const val CHILD_OWNER = "child"
private const val REPORT_COUNT = 16
private const val MS_PER_SECOND = 1000L
private const val ZERO_WIDTH_JOINER = 0x200D
private val TAG_CHARACTERS = 0xE0020..0xE007F
private val LINE_BREAKS = setOf('\n'.code, '\u2028'.code, '\u2029'.code)
private val ACTIVE_TASKS = setOf("queued", "running")
private const val CANCELLING_TASK = "cancelling"
private val FINISHED_STATES = mapOf(
    "completed" to ChildState.Completed,
    "failed" to ChildState.Failed,
    "cancelled" to ChildState.Stopped,
)
private val TASK_STATES = mapOf(
    "succeeded" to ChildState.Completed,
    "blocked" to ChildState.Blocked,
    "failed" to ChildState.Failed,
    "interrupted" to ChildState.Failed,
    "cancelled" to ChildState.Stopped,
)

internal enum class ChildState { Working, Completed, Blocked, Failed, Stopped, Unknown }

internal fun childSession(root: String, taskId: String): String = "$root$CHILD_SEPARATOR$taskId"

internal fun childOf(root: String, sessionId: String): String? =
    sessionId.removePrefix("$root$CHILD_SEPARATOR").takeIf { it != sessionId && validTaskId(it) }

private fun validTaskId(id: String): Boolean = id.isNotEmpty() && CHILD_SEPARATOR !in id && id.length <= CHILD_LABEL_LIMIT

internal fun visible(text: String?, limit: Int, multiline: Boolean = false): String? {
    if (text == null) return null
    val shown = StringBuilder()
    var index = 0
    while (index < text.length && shown.length < limit) {
        val point = text.codePointAt(index)
        index += Character.charCount(point)
        val type = Character.getType(point).toByte()
        when {
            point in LINE_BREAKS || point == '\t'.code -> shown.append(if (multiline && point != '\t'.code) '\n' else ' ')
            type == Character.CONTROL || type == Character.SURROGATE || type == Character.UNASSIGNED -> Unit
            type == Character.FORMAT && point != ZERO_WIDTH_JOINER && point !in TAG_CHARACTERS -> Unit
            else -> shown.appendCodePoint(point)
        }
    }
    return shown.toString().trim().takeIf { it.isNotEmpty() }
}

private fun JSONObject.natural(name: String): Long? = (opt(name) as? Number)?.toLong()?.takeIf { it >= 0 }

private fun JSONObject.line(name: String): String? = visible(text(name), CHILD_LABEL_LIMIT)

private fun JSONObject.paragraph(name: String, limit: Int): String? = visible(text(name), limit, multiline = true)

internal data class ChildSpawned(
    val taskId: String,
    val parentSessionId: String,
    val parentToolCallId: String?,
    val parentPromptId: String?,
    val label: String?,
    val startedAt: Long?,
) {
    companion object {
        fun parse(root: String, params: JSONObject): ChildSpawned? {
            val taskId = params.text("subagentId")?.takeIf(::validTaskId) ?: return null
            val session = childSession(root, taskId)
            if (params.has("childSessionId") && params.text("childSessionId") != session) return null
            val parent = if (params.isNull("parentSessionId")) root else params.text("parentSessionId") ?: return null
            if (parent != root && (parent == session || childOf(root, parent) == null)) return null
            return ChildSpawned(
                taskId = taskId,
                parentSessionId = parent,
                parentToolCallId = params.text("parentToolCallId")?.takeIf { it.isNotEmpty() },
                parentPromptId = params.text("parentPromptId")?.takeIf { it.isNotEmpty() },
                label = params.line("description"),
                startedAt = params.natural("startedAt")?.times(MS_PER_SECOND),
            )
        }
    }
}

internal fun JSONObject.childActivity(): String? = line("activity")

internal data class ChildFinished(val state: ChildState, val error: String?, val output: String?) {
    companion object {
        fun parse(params: JSONObject) = ChildFinished(
            state = FINISHED_STATES[params.text("status")] ?: ChildState.Unknown,
            error = params.paragraph("error", TEXT_LIMIT),
            output = params.paragraph("output", RESULT_LIMIT),
        )
    }
}

internal sealed interface ChildOwner {
    data object Main : ChildOwner
    data class Delegated(val invocationId: String) : ChildOwner
}

internal data class ChildTask(
    val taskId: String,
    val invocationId: String,
    val callId: String?,
    val label: String?,
    val state: ChildState,
    val cancelling: Boolean,
    val background: Boolean,
    val owner: ChildOwner,
    val startedAt: Long?,
    val result: String?,
    val error: String?,
    val reports: List<String>,
) {
    companion object {
        fun parse(task: JSONObject): ChildTask? {
            if (task.text("kind") != AGENT_KIND) return null
            val taskId = task.text("task_id")?.takeIf(::validTaskId) ?: return null
            val invocationId = task.text("invocation_id")?.takeIf { it.isNotEmpty() } ?: return null
            val ownerJson = task.optJSONObject("owner")
            val owner = when (ownerJson?.text("kind")) {
                MAIN_OWNER -> ChildOwner.Main
                CHILD_OWNER -> ChildOwner.Delegated(ownerJson.text("invocation_id") ?: return null)
                else -> return null
            }
            val wire = task.text("state")
            val state = when (wire) {
                in ACTIVE_TASKS, CANCELLING_TASK -> ChildState.Working
                else -> TASK_STATES[wire] ?: ChildState.Unknown
            }
            val outcome = task.optJSONObject("result")
            val output = outcome?.paragraph("output", RESULT_LIMIT)
            return ChildTask(
                taskId = taskId,
                invocationId = invocationId,
                callId = task.text("call_id")?.takeIf { it.isNotEmpty() },
                label = task.line("label"),
                state = state,
                cancelling = wire == CANCELLING_TASK,
                background = task.optBoolean("background"),
                owner = owner,
                startedAt = task.natural("created_at")?.times(MS_PER_SECOND),
                result = output ?: task.paragraph("result_preview", RESULT_LIMIT),
                error = outcome?.paragraph("error", TEXT_LIMIT) ?: output?.takeIf { outcome?.optBoolean("is_error") == true }?.take(TEXT_LIMIT),
                reports = task.strings("reports").take(REPORT_COUNT).mapNotNull { visible(it, TEXT_LIMIT, multiline = true) },
            )
        }

        fun list(result: JSONObject): List<ChildTask> = result.objects("tasks").mapNotNull(::parse)
    }
}

internal data class ChildSave(val taskId: String, val invocationId: String, val messages: Int, val snapshotId: String?, val rewritten: Boolean) {
    companion object {
        fun parse(event: JSONObject): ChildSave? {
            val taskId = event.text("taskId") ?: return null
            val invocationId = event.text("invocationId") ?: return null
            val messages = event.natural("messages")?.toInt() ?: return null
            return ChildSave(taskId, invocationId, messages, event.text("snapshotId"), event.optBoolean("rewritten"))
        }
    }
}

internal data class ChildGuidance(val taskId: String, val id: String, val text: String, val superseded: String?) {
    companion object {
        fun parse(event: JSONObject): ChildGuidance? {
            val taskId = event.text("task_id") ?: return null
            val id = event.text("id") ?: return null
            val text = event.text("text")?.takeIf { it.isNotBlank() } ?: return null
            return ChildGuidance(taskId, id, text, event.text("superseded"))
        }
    }
}

internal data class ChildNotice(val key: String, val text: String, val messageIndex: Int) {
    companion object {
        /** What was added to a child's conversation for it to read, under one key live and saved. */
        fun parse(told: JSONObject): ChildNotice? {
            val event = told.optJSONObject("event")?.takeIf { it.text("type") == "injected" } ?: return null
            val id = event.text("message_id") ?: told.text("eventId") ?: return null
            return ChildNotice("$NOTICE:$id", event.text("text") ?: return null, told.optInt("messageIndex"))
        }
    }
}

internal data class PageRead(
    val position: Int?,
    val snapshotId: String?,
    val have: List<String>,
    val earlier: Boolean = false,
    val invocationId: String? = null,
) {
    fun params(root: String, taskId: String): JSONObject = JSONObject().put("sessionId", root).put("taskId", taskId).apply {
        invocationId?.let { put("invocationId", it) }
        if (position == null) put("from", "end") else put("cursor", position)
        snapshotId?.let { put("snapshotId", it) }
        if (have.isNotEmpty()) put("have", JSONArray(have))
    }
}

internal data class ChildPage(
    val invocationId: String,
    val updates: List<JSONObject>,
    val start: Int?,
    val end: Int?,
    val total: Int?,
    val nextCursor: Int?,
    val prevCursor: Int?,
    val snapshotId: String?,
    val snapshotChanged: Boolean,
    val stableIds: Boolean,
    val saved: Set<String>,
    val finished: Boolean,
    val dropped: Boolean,
    val notices: List<ChildNotice> = emptyList(),
) {
    companion object {
        fun parse(taskId: String, result: JSONObject): ChildPage? {
            if (result.text("taskId") != taskId) return null
            val invocationId = result.text("invocationId") ?: return null
            fun index(name: String) = result.natural(name)?.toInt()
            return ChildPage(
                invocationId = invocationId,
                updates = result.objects("updates").filter { it.text("sessionUpdate") != null },
                start = index("start"),
                end = index("end"),
                total = index("total"),
                nextCursor = index("nextCursor"),
                prevCursor = index("prevCursor"),
                snapshotId = result.text("snapshotId"),
                snapshotChanged = result.optBoolean("snapshotChanged"),
                stableIds = result.optBoolean("stableIds"),
                saved = result.strings("saved").toSet(),
                finished = result.optBoolean("finished"),
                dropped = result.optBoolean("dropped"),
                notices = result.objects("notices").mapNotNull(ChildNotice::parse).sortedBy { it.messageIndex },
            )
        }
    }
}

internal fun guideParams(root: String, taskId: String, message: String, interrupt: Boolean): JSONObject =
    JSONObject().put("sessionId", root).put("taskId", taskId).put("message", message).put("interrupt", interrupt)

internal fun cancelParams(root: String, taskId: String): JSONObject = JSONObject().put("sessionId", root).put("subagentId", taskId)

internal fun listParams(root: String): JSONObject = JSONObject().put("sessionId", root)
