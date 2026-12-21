package ai.caudra.android.chat

internal const val PREVIEW_SOURCE_CHARS = 2000
private val lineBreaks = Regex("[\\r\\n]+[ \\t]*")

internal fun previewSpans(source: String): List<Span> = buildList {
    val prefix = cut(source, PREVIEW_SOURCE_CHARS)
    val clipped = source.length > prefix.length
    val text = visible(prefix)
    if (text.isBlank()) return@buildList
    if (text.first().isLetter() && text.none { it in "*_~`[<&\\\r\n" }) {
        add(Span(if (clipped) "$text…" else text))
        return@buildList
    }
    val markdown = if (clipped || text.endsWith('…') || "](" in text || "**" in text || '`' in text) streamingText(text) else text
    fun inline(spans: List<Span>, marks: Marks) {
        for (span in spans) add(Span(span.text.replace(lineBreaks, " "), span.marks + marks))
    }
    fun blocks(parts: List<Block>, marks: Marks = Marks.None) {
        val start = size
        for (part in parts) {
            if (part is Block.Note || part is Block.Rule) continue
            if (size > start) add(Span(" · "))
            when (part) {
                is Block.Paragraph -> inline(part.spans, marks)
                is Block.Heading -> inline(part.spans, marks + Marks.Bold)
                is Block.Quote -> blocks(part.blocks, marks + Marks.Italic)
                is Block.Code -> add(Span(part.text.replace(lineBreaks, " ").ifBlank { part.language.ifBlank { "Code" } }, Marks.Code))
                is Block.Items -> part.items.forEachIndexed { index, item ->
                    if (index > 0) add(Span(" "))
                    val marker = when {
                        item.task != null -> "${taskLabel(item.task)}: "
                        part.ordered -> "${part.start + index}. "
                        else -> "• "
                    }
                    add(Span(marker))
                    blocks(item.blocks, marks)
                }
                is Block.Table -> (listOf(part.header) + part.rows).forEachIndexed { row, cells ->
                    if (row > 0) add(Span(" · "))
                    cells.forEachIndexed { column, cell ->
                        if (column > 0) add(Span("  "))
                        inline(cell, if (row == 0) marks + Marks.Bold else marks)
                    }
                }
                is Block.Note, Block.Rule -> Unit
            }
        }
    }
    blocks(parseMarkdown(markdown))
    if (clipped || isEmpty()) add(Span("…"))
}
