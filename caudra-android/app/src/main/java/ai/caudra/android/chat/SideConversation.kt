package ai.caudra.android.chat

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import org.json.JSONObject

internal const val MAX_SIDE_BYTES = 64 * 1024
private const val SIDE_FAILED = "The side question failed."
private val SIDE_COMMAND = Regex("""/(btw|catchup|new|summarize)(?:\s+([\s\S]*))?""")
private val SIDE_STEPS = setOf("session", "event", "thinking", "text")
internal const val SIDE_UNSUPPORTED = "This session doesn’t support side questions."
internal const val SIDE_BUSY = "Wait for the side question to finish or stop it first."
internal const val SIDE_CATCH_UP = "Catch me up"
internal const val SIDE_SUMMARY = "Summarize for chat"

internal enum class SideAction { Ask, CatchUp, NewThread, Summarize, RefinePlan, Suggest }

internal data class SideQuestion(val text: String, val action: SideAction = SideAction.Ask, val form: SideForm? = null) {
    val label get() = when (action) {
        SideAction.CatchUp -> SIDE_CATCH_UP
        SideAction.Summarize -> SIDE_SUMMARY
        SideAction.RefinePlan -> REFINE_PLAN
        SideAction.Suggest -> SUGGEST
        else -> text
    }

    fun params(session: String, fresh: Boolean, tasks: Boolean): JSONObject = JSONObject().put("sessionId", session).apply {
        put("question", if (action == SideAction.Ask || action == SideAction.NewThread) text else "")
        if (fresh && form == null) put("newThread", true)
        form?.include(this, action == SideAction.Suggest, tasks)
        when (action) {
            SideAction.CatchUp -> put("catchUp", JSONObject().put("focus", text))
            SideAction.Summarize -> put("summarize", JSONObject().put("target", "chat"))
            SideAction.RefinePlan -> put("summarize", JSONObject().put("target", "plan"))
            else -> Unit
        }
    }
}

internal fun sideCommand(text: String, inSheet: Boolean = false): SideQuestion? {
    val (command, rest) = SIDE_COMMAND.matchEntire(text.trim())?.destructured ?: return null
    return when (command) {
        "btw" -> SideQuestion(rest)
        "catchup" -> SideQuestion(rest, SideAction.CatchUp)
        "new" -> if (inSheet) SideQuestion(rest, SideAction.NewThread) else null
        else -> if (inSheet && rest.isEmpty()) SideQuestion("", SideAction.Summarize) else null
    }
}

internal enum class SideOutcome { Running, Answered, Cancelled, Failed, Interrupted }

internal class SideExchange(val id: String, params: JSONObject) {
    var runId by mutableStateOf((params.opt("runId") as? Number)?.toLong())
        private set
    var from by mutableStateOf<String?>(params.optJSONObject("controller")?.text("label") ?: "the terminal")
        private set
    var question by mutableStateOf<String?>(null)
        private set
    var entries by mutableStateOf(emptyList<Entry>())
        private set
    var prefill by mutableStateOf<Prefill?>(null)
        private set
    var wait by mutableStateOf<RequestWait?>(null)
        private set
    var outcome by mutableStateOf(SideOutcome.Running)
        private set
    var error by mutableStateOf<String?>(null)
        private set
    val aboutChat get() = !clarifying && !task
    private val task = params.text("taskId") != null
    var clarifying by mutableStateOf(params.optBoolean("clarifying"))
        private set
    var formKey by mutableStateOf<Any?>(null)
        private set
    private var suggesting by mutableStateOf(false)
    private var proposed by mutableStateOf<JSONObject?>(null)
    val suggestion get() = proposed.takeIf { suggesting && outcome == SideOutcome.Answered }
    val preview get() = proposed.takeIf { outcome == SideOutcome.Answered && formKey != null }
    val visibleEntries get() = if (preview != null || suggesting && outcome == SideOutcome.Running) {
        entries.filterNot { it is Message && it.role == Role.Agent }
    } else entries
    val missingSuggestion get() = suggesting && outcome == SideOutcome.Answered && proposed == null
    private var summary by mutableStateOf(false)
    private var answer by mutableStateOf<String?>(null)
    private var stream: Transcript? = Transcript()
    private var projected = false
    val result get() = answer.takeIf { summary && outcome == SideOutcome.Answered }

    fun accepted(request: SideQuestion, reply: JSONObject) {
        from = null
        runId = (reply.opt("runId") as? Number)?.toLong() ?: runId
        summary = request.action == SideAction.Summarize || request.action == SideAction.RefinePlan
        formKey = request.form?.key
        if (formKey != null) clarifying = true
        suggesting = request.action == SideAction.Suggest
        if (request.action != SideAction.CatchUp || question == null) question = request.label
    }

    fun used() { summary = false; suggesting = false }

    fun receive(method: String, params: JSONObject) {
        if (outcome != SideOutcome.Running) return
        runId = runId ?: (params.opt("runId") as? Number)?.toLong()
        when (method) {
            BTW_STARTED -> if (question == null || question == SIDE_CATCH_UP) question = params.text("question")
            BTW_UPDATE -> {
                when (params.text("type")) {
                    "event" -> params.optJSONObject("notification")?.let { stream?.event(it) }
                    "session" -> params.optJSONObject("update")?.let {
                        if (!projected) stream?.clear()
                        projected = true
                        stream?.apply(it)
                    }
                    "text", "thinking" -> if (!projected) {
                        val kind = if (params.text("type") == "text") "agent_message_chunk" else "agent_thought_chunk"
                        stream?.apply(JSONObject().put("sessionUpdate", kind).put("content",
                            JSONObject().put("type", "text").put("text", params.text("text"))))
                    }
                }
            }
            BTW_ENDED -> {
                outcome = when (params.text("outcome")) {
                    "answered" -> SideOutcome.Answered
                    "cancelled" -> SideOutcome.Cancelled
                    else -> SideOutcome.Failed
                }
                if (outcome == SideOutcome.Failed) error = params.text("error") ?: SIDE_FAILED
                val complete = params.text("answer")?.takeIf { it.isNotBlank() }
                answer = complete
                proposed = params.optJSONObject("suggestion")
                flush()
                if (complete != null && entries.none { it is Message && it.role == Role.Agent }) {
                    entries = entries + Message("answer", Role.Agent, complete)
                }
                stream = null
            }
        }
    }

    fun flush() {
        prefill = stream?.prefill
        wait = stream?.wait
        stream?.takeIf { it.changed }?.let { entries = it.snapshot() }
    }

    fun disconnect() {
        flush()
        stream = null
        if (outcome == SideOutcome.Running) outcome = SideOutcome.Interrupted
    }
}

internal class SideConversation {
    private var connection = 0L
    val exchanges = mutableStateListOf<SideExchange>()
    var about by mutableStateOf<SideForm?>(null)
        private set
    var aboutPlan by mutableStateOf(false)
        private set
    private var chatDraft by mutableStateOf("")
    var draft: String
        get() = about?.draft ?: chatDraft
        set(value) {
            val form = about
            if (form == null) chatDraft = value else form.draft = value
        }
    var open by mutableStateOf(false)
        private set
    var unread by mutableStateOf(false)
        private set
    var error by mutableStateOf<String?>(null)
    var fresh by mutableStateOf(false)
        private set
    private var pending by mutableStateOf<SideQuestion?>(null)
    val sending get() = pending != null
    var stopping by mutableStateOf<SideExchange?>(null)
    var features by mutableStateOf(emptyList<String>())
    val supported get() = "btw" in features
    val canReset get() = about == null && "btw/newThread" in features
    val canCatchUp get() = about == null && "btw/catchUp" in features
    val canSummarize get() = about == null && "btw/summarize" in features && exchanges.any { it.aboutChat && it.outcome == SideOutcome.Answered }
    val canSuggest get() = suggests(about)
    val visible get() = about?.let { form -> exchanges.filter { it.formKey === form.key } } ?: exchanges
    val active get() = exchanges.lastOrNull { it.outcome == SideOutcome.Running }
    val busy get() = sending || active != null

    fun show(form: SideForm? = null, plan: Boolean = false) {
        about = form
        aboutPlan = plan
        open = true
        unread = false
    }

    fun hide() { open = false; about = null }

    fun suggests(form: SideForm?) = form?.suggestable == true && "btw/suggest" in features

    /** Whether the latest answer fills [form]. */
    fun suggested(form: SideForm) = exchanges.lastOrNull()?.takeIf { it.formKey === form.key }?.suggestion != null

    fun reset() {
        if (!canReset || busy) return
        exchanges.clear()
        fresh = true
        error = null
        draft = ""
    }

    fun begin(request: SideQuestion): Boolean {
        error = when {
            !supported -> SIDE_UNSUPPORTED
            busy -> SIDE_BUSY
            (fresh && about == null || request.action == SideAction.NewThread) && !canReset -> "This session can’t start a new side thread."
            request.action == SideAction.CatchUp && !canCatchUp -> "This session doesn’t support catch-up."
            (request.action == SideAction.Summarize || request.action == SideAction.RefinePlan) && !canSummarize -> "There’s no side conversation to summarize yet."
            request.action == SideAction.Suggest && !canSuggest -> "This session can’t suggest answers for this form."
            request.text.toByteArray().size > MAX_SIDE_BYTES -> "Keep the side question under 64 KB."
            else -> null
        }
        if (error != null) return false
        if (request.action == SideAction.NewThread) reset()
        pending = request.takeIf { it.label.isNotBlank() }
        return sending
    }

    fun accepted(request: SideQuestion, reply: JSONObject) {
        pending = null
        if (request.form == null) fresh = false
        exchange(reply).accepted(request, reply)
    }

    fun refused(reason: String) {
        val request = pending
        if (request != null) {
            val form = request.form
            if (form != null && form.draft.isEmpty()) form.draft = request.text
            if (form == null && chatDraft.isEmpty()) chatDraft = when (request.action) {
                SideAction.CatchUp -> "/catchup ${request.text}".trimEnd()
                else -> request.text
            }
        }
        pending = null
        error = reason
        unread = !open
    }

    private fun exchange(params: JSONObject): SideExchange {
        val id = "$connection:${params.getString("asideId")}"
        return exchanges.lastOrNull { it.id == id } ?: SideExchange(id, params).also { exchanges.add(it) }
    }

    fun receive(method: String, params: JSONObject) {
        if (params.text("asideId").isNullOrBlank()) return
        if (method == BTW_UPDATE && params.text("type") !in SIDE_STEPS) return
        val exchange = exchange(params)
        exchange.receive(method, params)
        if (method == BTW_ENDED && stopping === exchange) stopping = null
        unread = !open
    }

    fun disconnect() {
        connection++
        if (about != null) hide()
        if (sending) refused("The connection closed before the server confirmed the side question.")
        exchanges.filter { it.outcome == SideOutcome.Running }.forEach { it.disconnect() }
        stopping = null
        features = emptyList()
    }
}
