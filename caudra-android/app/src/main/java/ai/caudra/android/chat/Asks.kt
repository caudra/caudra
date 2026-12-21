package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject

private const val AGENT_ASKS = "The agent asks"
private const val SUBAGENT_ASKS = "A subagent asks"
private const val FORM_ASKS = "A form needs answers"
private const val UNREADABLE_QUESTION = "The agent asked a question this app could not read."
private const val REJECT_PREFIX = "reject"
private const val DISMISSED_REPLY = "dismissed"
private const val DECLINED_REPLY = "declined"
private const val ANSWER_TEXT = "text"
private const val ANSWER_NUMBER = "number"
private const val ANSWER_BOOLEAN = "boolean"
private const val ANSWER_SECRET = "secret"
private const val ALLOW_ONCE = "allow_once"
private const val ALLOW_ALWAYS = "allow_always"
private const val REJECT_ONCE = "reject_once"
private const val REJECT_ALWAYS = "reject_always"

internal sealed interface Ask {
    val id: RpcId
    val sessionId: String

    val dismissal: JSONObject
}

internal data class PermissionOption(val id: String, val name: String, val kind: String) {
    val allows: Boolean get() = !kind.startsWith(REJECT_PREFIX)
}

internal class PermissionAsk(
    override val id: RpcId,
    override val sessionId: String,
    val review: PermissionReview,
    val options: List<PermissionOption>,
    val requester: String?,
) : Ask {
    override val dismissal: JSONObject get() = JSONObject().put("outcome", JSONObject().put("outcome", "cancelled"))

    val allowOnce: PermissionOption? get() = options.firstOrNull { it.kind == ALLOW_ONCE }
    val denyOnce: PermissionOption? get() = options.firstOrNull { it.kind == REJECT_ONCE }
    val lasting: List<PermissionOption> get() = options.filter { it.kind == ALLOW_ALWAYS || it.kind == REJECT_ALWAYS }

    fun selected(option: PermissionOption): JSONObject =
        JSONObject().put("outcome", JSONObject().put("outcome", "selected").put("optionId", option.id))
}

internal data class Choice(val label: String, val description: String)

internal sealed interface AnswerKind {
    data object Pick : AnswerKind
    data object YesNo : AnswerKind
    data class Text(val min: Int?, val max: Int?) : AnswerKind
    data class Number(val integer: Boolean, val min: Double?, val max: Double?) : AnswerKind
    data object Unsupported : AnswerKind
}

internal data class Question(
    val header: String,
    val text: String,
    val choices: List<Choice>,
    val multiple: Boolean,
    val answer: AnswerKind,
    val defaults: List<String>,
    val optional: Boolean,
    val custom: Boolean,
) {
    val legible: Boolean
        get() = safeText(header) && safeBlock(text) && defaults.all(::safeText) &&
            choices.all { it.label.isNotBlank() && safeText(it.label) && safeBlock(it.description) } &&
            choices.distinctBy { it.label }.size == choices.size

    val typed: Boolean get() = answer is AnswerKind.Text || answer is AnswerKind.Number || (answer == AnswerKind.Pick && choices.isEmpty())

    fun initialDraft(): QuestionDraft =
        if (typed) QuestionDraft(emptyList(), defaults.firstOrNull().orEmpty()) else QuestionDraft(defaults.filter { d -> choices.any { it.label == d } }, "")

    fun labels(draft: QuestionDraft): List<String>? {
        val typedText = draft.typed.trim()
        if (optional && typedText.isEmpty() && draft.picked.isEmpty()) return emptyList()
        return when (val kind = answer) {
            AnswerKind.Unsupported -> null
            AnswerKind.Pick, AnswerKind.YesNo -> {
                if (typedText.isNotEmpty() && !custom && !typed) return null
                if (draft.picked.any { picked -> choices.none { it.label == picked } }) return null
                val labels = if (typedText.isBlank()) draft.picked else draft.picked + typedText
                labels.takeIf { it.isNotEmpty() && (multiple || it.size == 1) && it.distinct().size == it.size }
            }
            is AnswerKind.Text -> typedText.takeIf {
                it.isNotEmpty() && (kind.min == null || it.length >= kind.min) && (kind.max == null || it.length <= kind.max)
            }?.let(::listOf)
            is AnswerKind.Number -> typedText.toDoubleOrNull()?.takeIf {
                it.isFinite() && (!kind.integer || it == Math.floor(it)) && (kind.min == null || it >= kind.min) && (kind.max == null || it <= kind.max)
            }?.let { listOf(typedText) }
        }
    }

    fun pick(draft: QuestionDraft, label: String): QuestionDraft = when {
        !multiple -> QuestionDraft(if (label in draft.picked) emptyList() else listOf(label), "")
        label in draft.picked -> draft.copy(picked = draft.picked - label)
        else -> draft.copy(picked = draft.picked + label)
    }
}

internal data class QuestionDraft(val picked: List<String>, val typed: String)

internal class QuestionAsk(
    override val id: RpcId,
    override val sessionId: String,
    val nativeId: String,
    val title: String,
    val questions: List<Question>,
    val secret: Boolean,
    /** The agent's own question takes a note for the agent with its answers; a server's form or a secret does not. */
    val takesNote: Boolean,
    val replaced: Boolean,
    val deferred: Boolean,
    val docked: Boolean,
    val secretName: String?,
    val replacesSecret: Boolean,
    val sender: String?,
) : Ask {
    val canEnterSecret: Boolean
        get() = secret && sender == null && !replaced && !deferred && safeBlock(title) && !secretName.isNullOrBlank() && safeText(secretName) &&
            questions.single().let { it.legible && it.choices.isEmpty() && it.defaults.isEmpty() }

    fun secretReply(value: String): JSONObject? {
        if (!canEnterSecret || value.isEmpty()) return null
        val reply = JSONObject().put("request_secret", "session").put("value", value)
        return JSONObject().put("reply", reply.toString())
    }

    val answerable: Boolean
        get() = !replaced && safeBlock(title) && questions.isNotEmpty() && questions.all { it.answer != AnswerKind.Unsupported && it.legible }

    override val dismissal: JSONObject get() = JSONObject().put("reply", if (secret) DECLINED_REPLY else DISMISSED_REPLY)

    fun reply(drafts: List<QuestionDraft>, note: String = ""): JSONObject? {
        if (!answerable || drafts.size != questions.size) return null
        val answers = JSONArray()
        questions.forEachIndexed { index, question ->
            val labels = question.labels(drafts[index]) ?: return null
            answers.put(JSONArray().apply { labels.forEach { put(it) } })
        }
        val noted = note.trim().takeIf { takesNote && it.isNotEmpty() }
            ?: return JSONObject().put("reply", answers.toString())
        return JSONObject().put("reply", JSONObject().put("answers", answers).put("note", noted).toString())
    }
}

internal class UnsupportedAsk(
    override val id: RpcId,
    override val sessionId: String,
    val message: String,
    override val dismissal: JSONObject,
) : Ask

internal fun parseAsk(request: Inbound.Request): Ask? {
    val params = request.params
    val sessionId = params.text("sessionId").orEmpty()
    return when (request.method) {
        REQUEST_PERMISSION -> permission(request.id, sessionId, params)
        NATIVE_QUESTION -> question(request.id, sessionId, params)
            ?: UnsupportedAsk(request.id, sessionId, UNREADABLE_QUESTION, JSONObject().put("reply", DISMISSED_REPLY))
        ELICITATION -> UnsupportedAsk(request.id, sessionId, params.text("message") ?: FORM_ASKS, JSONObject().put("action", "decline"))
        else -> null
    }
}

private fun permission(id: RpcId, sessionId: String, params: JSONObject): PermissionAsk {
    val call = params.optJSONObject("toolCall") ?: JSONObject()
    val options = params.objects("options").mapNotNull { option ->
        val optionId = option.text("optionId") ?: return@mapNotNull null
        PermissionOption(optionId, option.text("name") ?: optionId, option.text("kind").orEmpty())
    }
    val replaced = params.optJSONObject("_meta")?.optJSONObject("caudra")?.optBoolean("replaced") == true
    val valid = options.size == params.optJSONArray("options")?.length() && options.all { it.id.isNotBlank() } &&
        options.distinctBy { it.id }.size == options.size
    val requester = params.text("subagentId") ?: call.optJSONObject("_meta")?.optJSONObject("caudra")?.text("subagentId")
    val review = permissionReview(call, replaced || !valid || (requester != null && !safeText(requester)), options.map { it.name })
    return PermissionAsk(id, sessionId, review, if (valid) options else emptyList(), requester)
}

private fun question(id: RpcId, sessionId: String, params: JSONObject): QuestionAsk? {
    val form = params.optJSONObject("question") ?: return null
    val asked = form.optJSONArray("questions") ?: return null
    val source = if (form.isNull("source")) null else form.optJSONObject("source") ?: return null
    val subagent = params.text("subagentId")
    val sender = if (source != null) source.text("server") ?: return null else subagent
    if (sender != null && (sender.isBlank() || !safeText(sender))) return null
    val questions = (0 until asked.length()).map { index ->
        askedQuestion(asked.optJSONObject(index) ?: return null, source == null) ?: return null
    }
    val delivery = form.optJSONObject("delivery")
    val answer = asked.optJSONObject(0)?.optJSONObject("answer")
    val secret = questions.size == 1 && answer?.text("kind") == ANSWER_SECRET
    return QuestionAsk(
        id = id,
        sessionId = sessionId,
        nativeId = form.text("request_id").orEmpty(),
        title = if (source != null) source.text("message") ?: return null else if (subagent != null) SUBAGENT_ASKS else AGENT_ASKS,
        sender = sender,
        questions = questions,
        secret = secret,
        takesNote = source == null && !secret,
        secretName = answer?.text("name"),
        replacesSecret = answer?.optBoolean("replaces") == true,
        deferred = delivery?.text("kind") == "deferred",
        docked = delivery?.optBoolean("docked", false) == true,
        replaced = params.optJSONObject("_meta")?.optJSONObject("caudra")?.optBoolean("replaced") == true,
    )
}

private fun askedQuestion(question: JSONObject, agent: Boolean): Question? {
    val text = question.text("question") ?: return null
    val answer = if (question.isNull("answer")) null else question.optJSONObject("answer") ?: return null
    val options = if (question.has("options")) question.optJSONArray("options") ?: return null else JSONArray()
    val choices = (0 until options.length()).map { index ->
        val option = options.optJSONObject(index) ?: return null
        Choice(option.text("label") ?: return null, option.text("description").orEmpty())
    }
    val kind = if (answer == null) AnswerKind.Pick else when (answer.text("kind")) {
        ANSWER_BOOLEAN -> if (choices.map { it.label } == listOf("Yes", "No") && !question.optBoolean("multiple")) AnswerKind.YesNo else AnswerKind.Unsupported
        ANSWER_TEXT -> AnswerKind.Text(answer.optCount("min_length"), answer.optCount("max_length"))
        ANSWER_NUMBER -> AnswerKind.Number(answer.optBoolean("integer"), answer.optNumber("minimum"), answer.optNumber("maximum"))
        else -> AnswerKind.Unsupported
    }
    return Question(
        header = question.text("header").orEmpty(),
        text = text,
        choices = choices,
        custom = agent && kind == AnswerKind.Pick,
        optional = question.optBoolean("optional") || (agent && kind == AnswerKind.Pick),
        multiple = question.optBoolean("multiple"),
        answer = kind,
        defaults = question.strings("default"),
    )
}

private fun JSONObject.optCount(name: String): Int? = (opt(name) as? Number)?.toInt()

private fun JSONObject.optNumber(name: String): Double? = (opt(name) as? Number)?.toDouble()
