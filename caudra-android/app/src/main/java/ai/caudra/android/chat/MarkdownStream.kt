package ai.caudra.android.chat

import kotlin.math.abs

private const val NO_FENCE = 0
private const val MIN_FENCE = 3
private const val MAX_INDENT = 3
private const val MAX_ORDINAL_DIGITS = 9
private const val MAX_EMPHASIS_RUN = 3
private const val STRIKE_RUN = 2
private const val MIN_LINK_LABEL = 2
private const val TRAILING_OPENERS = "*_~`["
private const val AMBIGUOUS_STARTS = "-*+0123456789`~$\\"
private const val DELIMITER_CELL = "---"
private const val DELIMITER_CHARS = "|:- \t\r"

internal class MarkdownChunks {
    private var source = ""
    private val settled = ArrayList<String>()
    private var settledEnd = 0
    private var settledDefinitions = false
    private var tailDefinitions = false

    fun split(text: String): List<String> {
        if (text.length < settledEnd || !text.regionMatches(0, source, 0, settledEnd)) {
            settled.clear()
            settledEnd = 0
            settledDefinitions = false
        }
        source = text
        while (true) {
            val next = boundary(text, settledEnd)
            if (next < 0) break
            settled += text.substring(settledEnd, next)
            settledDefinitions = settledDefinitions || tailDefinitions
            settledEnd = next
        }
        return if (settledDefinitions || tailDefinitions) listOf(text) else settled + text.substring(settledEnd)
    }

    private fun boundary(text: String, from: Int): Int {
        tailDefinitions = false
        var fence = NO_FENCE
        var afterBlank = false
        var start = from
        while (start < text.length) {
            val end = lineEnd(text, start)
            val first = firstNonSpace(text, start, end)
            val blank = first == end
            if (afterBlank && !blank && !continuation(text, start, end) && (end < text.length || !ambiguous(text, start, end))) return start
            if (fence == NO_FENCE && definition(text, start, first, end)) tailDefinitions = true
            fence = fenceAfter(fence, text, start, end)
            afterBlank = fence == NO_FENCE && blank
            start = end + 1
        }
        return -1
    }
}

internal fun markdownChunks(text: String): List<String> = MarkdownChunks().split(text)

internal fun streamingText(text: String): String {
    var fence = NO_FENCE
    var paragraph = 0
    var table = -1
    var heading = false
    var start = 0
    while (start < text.length) {
        val end = lineEnd(text, start)
        val first = firstNonSpace(text, start, end)
        if (fence != NO_FENCE) {
            fence = fenceAfter(fence, text, start, end)
            if (fence == NO_FENCE) paragraph = minOf(end + 1, text.length)
        } else {
            fence = fenceAfter(NO_FENCE, text, start, end)
            val content = fence == NO_FENCE && first < end
            val pipe = content && text[first] == '|'
            table = if (pipe) if (table < 0) start else table else -1
            when {
                fence != NO_FENCE || pipe -> Unit
                !content -> paragraph = minOf(end + 1, text.length)
                heading || text[first] == '#' || listMarker(text, first, end) -> paragraph = start
            }
            heading = content && text[first] == '#'
        }
        start = end + 1
    }
    return when {
        fence != NO_FENCE -> text
        table >= 0 -> closeTable(text, table)
        else -> withoutSetextUnderline(text).let { healInline(it, minOf(paragraph, it.length)) }
    }
}

private fun lineEnd(text: String, start: Int): Int = text.indexOf('\n', start).let { if (it < 0) text.length else it }

private fun firstNonSpace(text: String, start: Int, end: Int): Int {
    var at = start
    while (at < end && text[at].isWhitespace()) at++
    return at
}

private fun trimEnd(text: CharSequence, from: Int, to: Int): Int {
    var end = to
    while (end > from && text[end - 1].isWhitespace()) end--
    return end
}

private fun indexIn(text: String, char: Char, start: Int, end: Int): Int {
    for (at in start until end) if (text[at] == char) return at
    return -1
}

private fun runEnd(text: String, start: Int, end: Int, mark: Char): Int {
    var at = start
    while (at < end && text[at] == mark) at++
    return at
}

private fun listMarker(text: String, at: Int, end: Int): Boolean {
    val mark = text[at]
    if (mark == '-' || mark == '*' || mark == '+') return at + 1 == end || text[at + 1].isWhitespace()
    var digit = at
    while (digit < end && digit - at < MAX_ORDINAL_DIGITS && text[digit] in '0'..'9') digit++
    return digit > at && digit < end && (text[digit] == '.' || text[digit] == ')') && (digit + 1 == end || text[digit + 1].isWhitespace())
}

private fun continuation(text: String, start: Int, end: Int): Boolean {
    val first = text[start]
    return first.isWhitespace() || first == '>' || first == '|' || listMarker(text, start, end)
}

private fun ambiguous(text: String, start: Int, end: Int) = start == end || text[start] in AMBIGUOUS_STARTS

private fun definition(text: String, start: Int, first: Int, end: Int): Boolean {
    if (first - start > MAX_INDENT || first == end || text[first] != '[') return false
    val close = indexIn(text, ']', first + 1, end)
    return close > first + 1 && close + 1 < end && text[close + 1] == ':'
}

private fun fenceAfter(fence: Int, text: String, start: Int, end: Int): Int {
    var at = start
    while (at < end && text[at] == ' ') at++
    if (at - start > MAX_INDENT || at == end) return fence
    val mark = text[at]
    if (mark != '`' && mark != '~') return fence
    val run = runEnd(text, at, end, mark)
    val length = run - at
    if (length < MIN_FENCE) return fence
    if (fence != NO_FENCE) {
        val closes = (mark == '`') == (fence > 0) && length >= abs(fence) && firstNonSpace(text, run, end) == end
        return if (closes) NO_FENCE else fence
    }
    if (mark == '`' && indexIn(text, '`', run, end) >= 0) return fence
    return if (mark == '`') length else -length
}

private fun withoutSetextUnderline(text: String): String {
    val last = text.lastIndexOf('\n') + 1
    if (last == 0 || last == text.length) return text
    val previous = text.lastIndexOf('\n', last - 2) + 1
    if (firstNonSpace(text, previous, last - 1) == last - 1) return text
    var at = last
    while (at < text.length && text[at] == ' ') at++
    if (at - last > MAX_INDENT || at == text.length || text[at] != '-' && text[at] != '=') return text
    return if (firstNonSpace(text, runEnd(text, at, text.length, text[at]), text.length) == text.length) text.substring(0, last) else text
}

private fun closeTable(text: String, start: Int): String {
    val rows = text.substring(start).split('\n').toMutableList()
    val columns = cellCount(rows[0])
    if (columns == 0) return text
    val delimited = rows.size > 1 && rows[1].all { it in DELIMITER_CHARS }
    val last = rows.lastIndex
    if (last != 1 || !delimited) rows[last] = healInline(rows[last], lastPipe(rows[last]) + 1)
    when {
        last == 0 -> rows += delimiter(columns, "")
        delimited -> rows[1] = delimiter(columns, rows[1])
        else -> rows.add(1, delimiter(columns, ""))
    }
    return text.substring(0, start) + rows.joinToString("\n")
}

private fun cellCount(row: String): Int {
    val cells = row.trim().removePrefix("|")
    if (cells.isBlank()) return 0
    var count = 1
    var at = 0
    while (at < cells.length) {
        if (cells[at] == '\\') at++
        else if (cells[at] == '|' && at < cells.lastIndex) count++
        at++
    }
    return count
}

private fun lastPipe(row: String): Int {
    var pipe = -1
    var at = 0
    while (at < row.length) {
        if (row[at] == '\\') at++
        else if (row[at] == '|') pipe = at
        at++
    }
    return pipe
}

private fun delimiter(columns: Int, partial: String): String {
    val given = partial.trim().removePrefix("|").removeSuffix("|").split('|')
    return (0 until columns).joinToString(" | ", "| ", " |") { column ->
        val cell = given.getOrNull(column)?.trim().orEmpty()
        (if (cell.startsWith(':')) ":" else "") + DELIMITER_CELL + (if (cell.length > 1 && cell.endsWith(':')) ":" else "")
    }
}

private class Delimiter(val mark: Char, val length: Int, val at: Int)

private fun Char.punctuation() = !isLetterOrDigit() && !isWhitespace()

private fun emphasis(text: String, from: Int, end: Int, start: Int, run: Int, frames: ArrayList<Delimiter>) {
    val mark = text[start]
    val length = run - start
    if (length > MAX_EMPHASIS_RUN || mark == '~' && length != STRIKE_RUN) return
    val before = if (start > from) text[start - 1] else ' '
    val after = if (run < end) text[run] else ' '
    val left = !after.isWhitespace() && (!after.punctuation() || before.isWhitespace() || before.punctuation())
    val right = !before.isWhitespace() && (!before.punctuation() || after.isWhitespace() || after.punctuation())
    val opens = when (mark) {
        '_' -> left && (!right || before.punctuation())
        '*' -> left && !(before.isLetterOrDigit() && after.isLetterOrDigit())
        else -> left
    }
    val closes = if (mark == '_') right && (!left || after.punctuation()) else right
    val match = if (closes) frames.indexOfLast { it.mark == mark } else -1
    if (match >= 0) frames.subList(match, frames.size).clear() else if (opens) frames += Delimiter(mark, length, start)
}

private fun dropTrailingOpeners(text: String, from: Int, end: Int): Int {
    var start = end
    while (start > from && text[start - 1] in TRAILING_OPENERS && !(start - 2 >= from && text[start - 2] == '\\')) start--
    if (start == end) return end
    if (start > from && text[start - 1] == '!' && text[start] == '[') start--
    if (start > from && text[start - 1].isLetterOrDigit()) return end
    return if (runEnd(text, start, end, '`') == end) end else start
}

private fun imageOpener(text: String, from: Int, at: Int) =
    if (at > from && text[at - 1] == '!' && !(at - 2 >= from && text[at - 2] == '\\')) at - 1 else at

private fun healInline(text: String, from: Int): String {
    val trimmed = trimEnd(text, from, text.length)
    val end = dropTrailingOpeners(text, from, trimmed)
    val frames = ArrayList<Delimiter>()
    val brackets = ArrayList<Int>()
    var code = -1
    var codeLength = 0
    var link = -1
    var label = -1
    var depth = 0
    var at = from
    while (at < end) {
        val char = text[at]
        when {
            code >= 0 -> at = if (char == '`') runEnd(text, at, end, '`').also { if (it - at == codeLength) code = -1 } else at + 1
            link >= 0 -> {
                when (char) {
                    '\\' -> at++
                    '(' -> depth++
                    ')' -> if (depth > 0) depth-- else {
                        val opened = link
                        frames.removeAll { it.at > opened }
                        link = -1
                    }
                }
                at++
            }
            char == '\\' -> at += 2
            char == '`' -> {
                val run = runEnd(text, at, end, '`')
                code = at
                codeLength = run - at
                at = run
            }
            char == '[' -> brackets += at++
            char == ']' -> {
                if (brackets.isNotEmpty()) {
                    val open = brackets.removeAt(brackets.lastIndex)
                    if (at + 1 < end && text[at + 1] == '(') {
                        link = open
                        label = at
                        depth = 0
                        at++
                    }
                }
                at++
            }
            char == '*' || char == '_' || char == '~' -> {
                val run = runEnd(text, at, end, char)
                emphasis(text, from, end, at, run, frames)
                at = run
            }
            else -> at++
        }
    }
    var stop = end
    val cuts = ArrayList<IntRange>()
    val closers = StringBuilder()
    when {
        link >= 0 -> {
            stop = label
            cuts += imageOpener(text, from, link)..link
        }
        code >= 0 -> if (trimEnd(text, code + codeLength, end) == code + codeLength) stop = code else closers.append("`".repeat(codeLength))
    }
    val open = brackets.lastOrNull()
    if (link < 0 && open != null && open < stop && stop - open > MIN_LINK_LABEL && text[open + 1] != '^' && !text[open + 1].isWhitespace()) {
        cuts += imageOpener(text, from, open)..open
    }
    for (frame in frames.asReversed()) {
        if (frame.at >= stop) continue
        val content = frame.at + frame.length
        if (trimEnd(text, content, stop) == content) cuts += frame.at until content
        else repeat(frame.length) { closers.append(frame.mark) }
    }
    if (cuts.isEmpty() && closers.isEmpty() && stop == trimmed) return text
    val out = StringBuilder(stop + closers.length)
    var copied = 0
    for (cut in cuts.sortedBy { it.first }) {
        out.append(text, copied, cut.first)
        copied = cut.last + 1
    }
    out.append(text, copied, stop)
    if (closers.isNotEmpty()) {
        out.setLength(trimEnd(out, 0, out.length))
        out.append(closers)
    }
    return out.toString()
}
