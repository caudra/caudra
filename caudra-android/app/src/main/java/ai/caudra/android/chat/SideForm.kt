package ai.caudra.android.chat

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import org.json.JSONArray
import org.json.JSONObject

private const val MAX_FIELDS = 64
internal const val SUGGEST = "Suggest an answer"

internal class SideForm private constructor(val ask: QuestionAsk, private val context: String, private val source: Boolean) {
    val key = Any()
    var draft by mutableStateOf("")
    val suggestable = !source && ask.questions.size <= MAX_FIELDS && ask.questions.all { it.choices.size <= MAX_FIELDS }

    fun include(params: JSONObject, suggest: Boolean, tasks: Boolean) {
        val clarify = JSONObject().put("context", context)
        if (tasks && !source && !ask.deferred) params.put("taskId", ask.sender)
        if (suggest) {
            params.put("suggest", true)
            clarify.put("questions", JSONArray(ask.questions.map { question ->
                JSONObject().put("labels", JSONArray(question.choices.map { it.label })).put("multiple", question.multiple)
                    .put("typed", question.answer is AnswerKind.Text || question.answer is AnswerKind.Number)
            }))
        }
        params.put("clarify", clarify)
    }

    fun apply(drafts: List<QuestionDraft>, suggestion: JSONObject): List<QuestionDraft>? {
        if (!suggestable || drafts.size != ask.questions.size) return null
        val next = drafts.toMutableList()
        for (answer in suggestion.objects("answers")) {
            val index = (answer.opt("question") as? Int ?: continue) - 1
            val question = ask.questions.getOrNull(index) ?: continue
            val before = next[index]
            val words = answer.text("custom")?.trim()?.takeIf { it.isNotEmpty() && safeBlock(it) && (question.typed || question.custom) }
            val picks = answer.strings("pick").filter { label -> question.choices.any { it.label == label } }
            val draft = when {
                question.typed -> QuestionDraft(emptyList(), words ?: continue)
                question.multiple -> QuestionDraft((before.picked + picks).distinct(), words ?: before.typed)
                picks.isNotEmpty() -> QuestionDraft(listOf(picks.first()), "")
                words != null -> QuestionDraft(emptyList(), words)
                else -> continue
            }
            if (question.labels(draft) != null) next[index] = draft
        }
        return next.takeUnless { it == drafts }
    }

    companion object {
        fun from(ask: QuestionAsk, source: Boolean): SideForm? {
            if (ask.secret || !ask.answerable) return null
            val text = StringBuilder()
            ask.questions.forEachIndexed { index, question ->
                if (index > 0) text.append("\n\n")
                val header = question.header.ifBlank { "Q${index + 1}" }
                text.appendLine("About: ${index + 1}/${ask.questions.size} · $header")
                text.appendLine(question.text)
                text.append("(${question.kind()}")
                if (question.optional && !question.custom) text.append(", optional")
                text.append(")")
                for (choice in question.choices) {
                    text.append("\n- ${choice.label}")
                    if (choice.description.isNotEmpty()) text.append("\n  ${choice.description}")
                }
                if (text.length > MAX_SIDE_BYTES) return null
            }
            val context = text.toString()
            if (context.toByteArray().size > MAX_SIDE_BYTES) return null
            return SideForm(ask, context, source)
        }
    }
}

private fun Question.kind(): String = when (val kind = answer) {
    AnswerKind.Pick -> if (multiple) "multiple answers" else "single answer"
    AnswerKind.YesNo -> "yes or no"
    is AnswerKind.Text -> buildString {
        append("text")
        kind.min?.let { append(", at least $it characters") }
        kind.max?.let { append(", at most $it characters") }
    }
    is AnswerKind.Number -> buildString {
        append(if (kind.integer) "a whole number" else "a number")
        kind.min?.let { append(", at least $it") }
        kind.max?.let { append(", at most $it") }
    }
    AnswerKind.Unsupported -> ""
}
