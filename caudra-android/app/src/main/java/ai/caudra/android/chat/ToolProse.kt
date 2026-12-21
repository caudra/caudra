package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject

private const val PROSE_PAGES = 4
private const val PREVIEW_SOURCE_CHARS = 2000
private const val MIN_FENCE = 3
private const val JSON_INDENT = 2
internal const val JSON_LANGUAGE = "json"
private val BACKTICKS = Regex("`+")
private val JSON_START = Regex("""^(?:\{\s*["}]|\[\s*["{\[\]0-9-]|\[\s*(?:true|false|null)\b)""")
private val NARRATIVE_TOOLS = setOf("task", "task_control", "skill", "websearch", "webfetch", "memory", "plan")

internal data class ProseSection(val title: String, val text: Clip)

internal fun proseOf(text: String): Clip {
    val body = visible(text).removeSuffix("\n")
    if (body.isEmpty()) return Clip(emptyList(), 0)
    val shown = markdownPage(body, PROSE_PAGES)
    if (shown.length == body.length) return Clip(shown.split('\n'), 0)
    val partial = if (body[shown.length] == '\n') 0 else 1
    return Clip(shown.split('\n'), breaksUpTo(body, COUNTED_LINES, shown.length) + partial)
}

internal fun codeFence(language: String, text: String): String {
    val longest = BACKTICKS.findAll(text).maxOfOrNull { it.value.length } ?: 0
    val fence = "`".repeat(maxOf(MIN_FENCE, longest + 1))
    return "$fence$language\n${text.removeSuffix("\n")}\n$fence"
}

internal fun jsonFence(value: Any): String {
    val pretty = when (value) {
        is JSONObject -> value.toString(JSON_INDENT)
        is JSONArray -> value.toString(JSON_INDENT)
        else -> value.toString()
    }
    return codeFence(JSON_LANGUAGE, pretty)
}

internal fun jsonOrProse(text: String): String {
    val trimmed = text.trim()
    val container = trimmed.endsWith('}') || trimmed.endsWith(']')
    return if (container && JSON_START.containsMatchIn(trimmed)) codeFence(JSON_LANGUAGE, trimmed) else text
}

internal fun ToolCall.narrativeOutput(): Boolean = !previewOnly && (tool ?: hints?.family ?: title) in NARRATIVE_TOOLS

internal fun plainPreview(markdown: String): String? =
    oneLine(parseMarkdown(cut(markdown, PREVIEW_SOURCE_CHARS)).joinToString(" ", transform = ::plainText)).takeIf(String::isNotBlank)

private fun plainText(block: Block): String = when (block) {
    is Block.Paragraph -> block.spans.joinToString("") { it.text }
    is Block.Heading -> block.spans.joinToString("") { it.text }
    is Block.Code -> block.text
    is Block.Quote -> block.blocks.joinToString(" ", transform = ::plainText)
    is Block.Items -> block.items.joinToString(" ") { item -> item.blocks.joinToString(" ", transform = ::plainText) }
    is Block.Table -> (block.header + block.rows.flatten()).joinToString(" ") { cell -> cell.joinToString("") { it.text } }
    is Block.Note, Block.Rule -> ""
}
