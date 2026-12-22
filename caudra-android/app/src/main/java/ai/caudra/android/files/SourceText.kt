package ai.caudra.android.files

import ai.caudra.android.chat.highlightShell
import ai.caudra.android.chat.shellLanguage
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.buildAnnotatedString

private const val MAX_SOURCE = 128 * 1024
private const val MAX_TOKENS = 1536
private val slashComments = setOf("kt", "kts", "java", "rs", "c", "h", "cpp", "hpp", "cc", "cs", "go", "swift", "js", "jsx", "mjs", "ts", "tsx", "jsonc", "dart", "php", "scala")
private val hashComments = setOf("py", "pyi", "rb", "toml", "yml", "yaml", "r", "ini", "conf", "properties")
private val keywords = ("abstract as async await break case catch class const continue data def default defer do else enum export extends false " +
    "final finally fn for from fun func function if impl import in interface internal is lambda let loop match mod mut namespace new nil " +
    "None null object override package pass private protected pub public raise ref return sealed self static struct suspend switch this " +
    "throw trait true try type typeof use val var void when where while yield True False").split(' ').toSet()
private val sqlKeywords = "select from join left right inner outer where and or by order group limit update set as union all insert into values delete create table null not".split(' ').toSet()

internal fun highlightSource(name: String, text: String, dark: Boolean): AnnotatedString {
    val ext = name.substringAfterLast('.').lowercase()
    if (shellLanguage(ext)) return highlightShell(text, dark)
    val slash = ext in slashComments
    val hash = ext in hashComments
    val sql = ext == "sql"
    if (text.length > MAX_SOURCE || !(slash || hash || sql || ext == "json" || ext == "css")) return AnnotatedString(text)
    fun ink(day: Long, night: Long) = SpanStyle(color = Color(if (dark) night else day))
    val keyword = ink(0xFF812095, 0xFFE6A5FF)
    val literal = ink(0xFF006446, 0xFF83E0B7)
    val number = ink(0xFF934300, 0xFFFFBD80)
    val comment = ink(0xFF575D6D, 0xFFB4B9CA)
    val symbol = ink(0xFF174E9C, 0xFF9DC5FF)
    return buildAnnotatedString {
        append(text)
        var at = 0
        var tokens = 0
        fun until(delimiter: String) {
            val end = text.indexOf(delimiter, at)
            at = if (end < 0) text.length else end + delimiter.length
        }
        while (at < text.length && tokens < MAX_TOKENS) {
            val start = at
            val ch = text[at++]
            val next = text.getOrNull(at)
            val style = when {
                hash && ch == '#' || slash && ch == '/' && next == '/' || sql && ch == '-' && next == '-' -> {
                    until("\n")
                    comment
                }
                (slash || sql || ext == "css") && ch == '/' && next == '*' -> {
                    at++
                    until("*/")
                    comment
                }
                ch == '"' || ch == '\'' || ch == '`' -> {
                    while (at < text.length) {
                        val part = text[at++]
                        if (part == ch || part == '\n' && ch != '`') break
                        if (part == '\\' && at < text.length) at++
                    }
                    if (text.getOrNull(at) == ':') symbol else literal
                }
                ch.isDigit() -> {
                    while (at < text.length && (text[at].isLetterOrDigit() || text[at] == '.' || text[at] == '_')) at++
                    number
                }
                ch.isLetter() || ch == '_' -> {
                    while (at < text.length && (text[at].isLetterOrDigit() || text[at] == '_')) at++
                    val word = text.substring(start, at)
                    val reserved = if (sql) word.lowercase() in sqlKeywords else word in keywords
                    when {
                        reserved -> keyword
                        text.getOrNull(at) == '(' || text.getOrNull(at) == ':' || word.first().isUpperCase() -> symbol
                        else -> continue
                    }
                }
                else -> continue
            }
            addStyle(style, start, at)
            tokens++
        }
    }
}

internal class SourceLines(val text: String) {
    private val starts: IntArray = IntArray(1 + text.count { it == '\n' }).also { offsets ->
        var next = 1
        text.forEachIndexed { index, c -> if (c == '\n') offsets[next++] = index + 1 }
    }
    val lineCount get() = starts.size

    fun line(offset: Int): Int = starts.binarySearch(offset).let { if (it < 0) -it - 1 else it + 1 }

    fun firstOffset(line: Int) = starts[line - 1]

    fun range(selection: TextRange): IntRange = line(selection.min)..line(maxOf(selection.min, selection.max - 1))

    fun offsets(lines: IntRange): TextRange {
        val start = firstOffset(lines.first)
        val end = starts.getOrNull(lines.last) ?: text.length
        return TextRange(start, end)
    }

    fun prompt(path: String, lines: IntRange, change: String?, dirty: Boolean): String {
        val range = offsets(lines)
        val snippet = text.substring(range.start, range.end).removeSuffix("\n").removeSuffix("\r")
        val reference = lines.reference(path)
        val request = if (change == null) "Explain the selected lines in $reference." else "Change $reference: ${change.trim()}"
        val note = if (dirty) " I have unsaved edits. Check the file before editing." else ""
        return "$request$note\n\n" + snippet.prependIndent("    ")
    }
}

internal fun IntRange.reference(path: String) = if (first == last) "$path:$first" else "$path:$first-$last"

internal fun matchOffsets(text: String, query: String): IntArray {
    if (query.isEmpty()) return intArrayOf()
    var found = IntArray(16)
    var count = 0
    var at = text.indexOf(query, ignoreCase = true)
    while (at >= 0) {
        if (count == found.size) found = found.copyOf(count * 2)
        found[count++] = at
        at = text.indexOf(query, at + query.length, ignoreCase = true)
    }
    return found.copyOf(count)
}
