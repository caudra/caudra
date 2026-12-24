package ai.caudra.android.chat

private const val REVIEW_HEADER = "<review>\nAddress each note on my previous message."
private const val REVIEW_END = "</review>"
private const val NOTE_END = "</note>"
internal const val MAX_NOTES = 32
private val noteTags = mapOf(
    "Reply" to "<note>",
    "Your message" to "<note surface=\"your message\">",
    "Thinking" to "<note surface=\"thinking\">",
    "Tool call" to "<note surface=\"tool call\">",
    "Tool result" to "<note surface=\"tool result\">",
)

internal data class PassageSource(val key: String, val label: String, val text: String)

internal fun Entry.passageSources(): List<PassageSource> = buildList {
    when (this@passageSources) {
        is Message -> if (text.isNotBlank()) {
            val label = when (role) {
                Role.Agent -> "Reply"
                Role.User -> "Your message"
                Role.Thought -> "Thinking"
            }
            add(PassageSource(key, label, text))
        }
        is ToolCall -> {
            if (!input.isNullOrBlank()) add(PassageSource(key, "Tool call", input))
            if (!output.isNullOrBlank() && !previewOnly && deferred == null) add(PassageSource(key, "Tool result", output))
        }
        is Compaction, is Notices -> Unit
    }
}

internal data class PassageNote(
    val label: String,
    val quote: String,
    val comment: String,
    val first: Int,
    val last: Int,
    val sourceKey: String? = null,
)

internal fun passageLines(text: String): List<String> =
    if (text.isEmpty()) emptyList() else text.replace("\r\n", "\n").removeSuffix("\n").split('\n')

internal fun quoteMessage(text: String): String =
    text.lineSequence().joinToString("\n") { if (it.isEmpty()) ">" else "> $it" }

private fun reviewWhitespace(c: Char): Boolean = c in '\t'..'\r' || c == '\u0085' || Character.isSpaceChar(c)

internal fun compileReview(notes: List<PassageNote>): String = buildString {
    append(REVIEW_HEADER)
    for (note in notes) {
        append("\n\n").appendLine(noteTags.getValue(note.label))
        val lines = passageLines(note.quote)
        for (line in lines) appendLine("> $line".trimEnd(::reviewWhitespace))
        if (note.quote.endsWith('\n') && note.last - note.first == lines.size) appendLine(">")
        appendLine(note.comment.trim(::reviewWhitespace))
        append(NOTE_END)
    }
    append('\n').append(REVIEW_END)
}

internal data class ReviewedMessage(val prefix: String, val notes: List<PassageNote>)

internal fun reviewedMessage(text: String): ReviewedMessage? {
    if (text.length > SHOWN_CHARS || !text.endsWith(REVIEW_END)) return null
    val start = text.indexOf(REVIEW_HEADER)
    if (start < 0) return null
    val prefix = text.substring(0, start)
    if (prefix.isNotEmpty() && (!prefix.endsWith("\n\n") || closeOpenBlocks(prefix) != prefix)) return null
    val notes = parseReview(text.substring(start)) ?: return null
    return if (notes.size > MAX_NOTES) null else ReviewedMessage(prefix.removeSuffix("\n\n"), notes)
}

internal fun parseReview(text: String): List<PassageNote>? {
    if (!text.startsWith("<review>") || !text.endsWith(REVIEW_END)) return null
    val block = text.replace("\r\n", "\n")
    val header = "$REVIEW_HEADER\n\n"
    val footer = "\n$NOTE_END\n$REVIEW_END"
    if (!block.startsWith(header) || !block.endsWith(footer)) return null
    val body = block.removePrefix(header).removeSuffix(footer)
    return body.split("\n$NOTE_END\n\n").map { note ->
        val lines = note.split('\n')
        val label = when (val tag = lines.first()) {
            "<note surface=\"assistant reply\">" -> "Reply"
            else -> noteTags.entries.firstOrNull { it.value == tag }?.key ?: return null
        }
        val quote = lines.subList(1, lines.size).takeWhile { it == ">" || it.startsWith("> ") }
        val rest = lines.subList(1 + quote.size, lines.size)
        for (line in rest) {
            if (line == "<review>" || line == REVIEW_END) return null
            if (line == "<note>" || line.startsWith("<note ") || line == NOTE_END) return null
        }
        val comment = rest.joinToString("\n").trim(::reviewWhitespace)
        if (comment.isEmpty()) return null
        PassageNote(label, quote.joinToString("\n") { it.drop(2) }, comment, 0, quote.lastIndex.coerceAtLeast(0))
    }
}
