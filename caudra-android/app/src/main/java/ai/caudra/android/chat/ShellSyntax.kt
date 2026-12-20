package ai.caudra.android.chat

import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString

private const val MAX_NESTING = 12
private const val MAX_SPANS = 768
private const val DARK_THRESHOLD = 0.5f
private const val BREAKS = " \t\r\n|&;()<>\"'`$\\"
private val LANGUAGES = setOf("sh", "bash", "zsh", "shell", "shellscript")
private val KEYWORDS = setOf("if", "then", "elif", "else", "fi", "while", "until", "do", "done", "case", "esac", "for", "select", "function", "{", "}", "!", "[[", "]]")
private val ASSIGNMENT = Regex("[a-zA-Z_][a-zA-Z0-9_]*\\+?=")
private val VARIABLE = Regex("""\$(?:\{[^}\n]*\}|[A-Za-z_][A-Za-z0-9_]*|[0-9#?@*$!-])""")
private val REDIRECT = Regex("""\d*(?:<<<|<<-|<<|&>>|&>|>>|>&|<&|>\||<>|>|<)""")
private val DELIMITER = Regex("""[ \t]*(['"]?)([A-Za-z0-9_]+)\1""")
private val DIAGNOSTIC = Regex("""(?im)^[ \t]*(?:\[[^\]\n]{1,24}]\s*)?(error|fatal|fail(?:ed|ure)?|panic|warn(?:ing)?|ok|pass(?:ed)?|success)\b""")

private enum class ShellInk(light: Long, dark: Long) {
    Command(0xFF174E9C, 0xFF9DC5FF),
    Operator(0xFF812095, 0xFFE6A5FF),
    StringValue(0xFF006446, 0xFF83E0B7),
    Option(0xFF934300, 0xFFFFBD80),
    Variable(0xFFA11B4F, 0xFFFFA6C3),
    Comment(0xFF575D6D, 0xFFB4B9CA);

    val day = SpanStyle(color = Color(light))
    val night = SpanStyle(color = Color(dark))
}

internal fun shellLanguage(language: String) = language.lowercase() in LANGUAGES

@Composable
internal fun shellText(text: String, output: Boolean = false): AnnotatedString {
    val dark = MaterialTheme.colorScheme.background.luminance() < DARK_THRESHOLD
    return remember(text, dark, output) { highlightShell(text, dark, output) }
}

internal fun highlightShell(text: String, dark: Boolean, output: Boolean = false): AnnotatedString = buildAnnotatedString {
    append(text)
    if (text.isEmpty() || !output && text.length > MAX_SCRIPT_CHARS) return@buildAnnotatedString
    val paint = { start: Int, end: Int, ink: ShellInk -> addStyle(if (dark) ink.night else ink.day, start, end) }
    if (output) {
        for (match in DIAGNOSTIC.findAll(text).take(MAX_SPANS)) {
            val label = match.groups[1] ?: continue
            val ink = when (label.value.lowercase()) {
                "warn", "warning" -> ShellInk.Option
                "ok", "pass", "passed", "success" -> ShellInk.StringValue
                else -> ShellInk.Variable
            }
            paint(label.range.first, label.range.last + 1, ink)
        }
    } else ShellScanner(text, paint).scan()
}

private class ShellScanner(private val text: String, private val paint: (Int, Int, ShellInk) -> Unit) {
    private var at = 0
    private var spans = 0

    private fun mark(end: Int, ink: ShellInk) {
        if (at < end && spans++ < MAX_SPANS) paint(at, end, ink)
        at = end
    }

    private fun lineEnd(end: Int): Int = text.indexOf('\n', at).takeIf { it in at until end } ?: end

    fun scan(end: Int = text.length, depth: Int = 0, close: Char? = null) {
        if (depth > MAX_NESTING) {
            at = end
            return
        }
        var command = true
        var boundary = true
        var assigning = false
        var program = ""
        var here: String? = null
        var stripTabs = false
        while (at < end && spans < MAX_SPANS) {
            val char = text[at]
            if (char == close) {
                mark(at + 1, ShellInk.Operator)
                return
            }
            if (char.isWhitespace()) {
                at++
                if (char == '\n') {
                    here?.let { heredoc(it, stripTabs, shellLanguage(program), end, depth) }
                    here = null
                    command = true
                    program = ""
                }
                boundary = true
                assigning = false
                continue
            }
            if (char == '#' && boundary) {
                mark(lineEnd(end), ShellInk.Comment)
                continue
            }
            if (text.startsWith("\\\n", at)) {
                at += 2
                continue
            }
            val redirect = if (char in "<>&" || boundary && char.isDigit()) REDIRECT.matchAt(text, at) else null
            if (redirect != null) {
                val op = redirect.value.trimStart(Char::isDigit)
                mark(redirect.range.last + 1, ShellInk.Operator)
                if (op == "<<" || op == "<<-") DELIMITER.matchAt(text, at)?.let {
                    here = it.groupValues[2]
                    stripTabs = op == "<<-"
                    mark(it.range.last + 1, ShellInk.Operator)
                }
                boundary = true
                continue
            }
            if (char in "|;&()") {
                mark(at + 1, ShellInk.Operator)
                if (char == '(') scan(end, depth + 1, ')')
                command = true
                boundary = true
                assigning = false
                continue
            }
            val assignment = if (command && boundary) ASSIGNMENT.matchAt(text, at) else null
            if (assignment != null) {
                mark(assignment.range.last, ShellInk.Variable)
                mark(at + 1, ShellInk.Operator)
                assigning = true
                boundary = false
                continue
            }
            when {
                char == '\\' -> mark(minOf(end, at + 2), ShellInk.Operator)
                char == '\'' || char == '"' || text.startsWith("$'", at) -> quote(end, depth)
                char == '$' || char == '`' -> expansion(end, depth)
                else -> {
                    var stop = at + 1
                    while (stop < end && text[stop] !in BREAKS) stop++
                    val word = text.substring(at, stop)
                    if (boundary && (command && word in KEYWORDS || word == "]]" || word == "in" && program in listOf("for", "case", "select"))) {
                        mark(stop, ShellInk.Operator)
                        program = word
                        command = word !in listOf("for", "case", "select", "function", "in", "[[")
                        boundary = false
                        continue
                    }
                    when {
                        command && boundary -> {
                            program = word.substringAfterLast('/')
                            mark(stop, ShellInk.Command)
                        }
                        boundary && word.startsWith('-') && word.length > 1 -> mark(at + word.substringBefore('=').length, ShellInk.Option)
                        word.all(Char::isDigit) -> mark(stop, ShellInk.Option)
                        else -> at = stop
                    }
                }
            }
            command = assigning
            boundary = false
        }
    }

    private fun expansion(end: Int, depth: Int) {
        val backtick = text[at] == '`'
        if (backtick || text.startsWith("$(", at)) {
            mark(at + if (backtick) 1 else 2, ShellInk.Operator)
            scan(end, depth + 1, if (backtick) '`' else ')')
        } else {
            val variable = VARIABLE.matchAt(text, at)
            if (variable == null) at++ else mark(minOf(end, variable.range.last + 1), ShellInk.Variable)
        }
    }

    private fun quote(end: Int, depth: Int) {
        val ansi = text[at] == '$'
        val delimiter = if (ansi) '\'' else text[at]
        var stop = at + if (ansi) 2 else 1
        while (stop < end && spans < MAX_SPANS) {
            val char = text[stop]
            when {
                char == delimiter -> {
                    stop++
                    break
                }
                char == '\\' && (ansi || delimiter == '"') -> stop += 2
                delimiter == '"' && (char == '$' || char == '`') -> {
                    mark(stop, ShellInk.StringValue)
                    expansion(end, depth)
                    stop = at
                }
                else -> stop++
            }
        }
        mark(minOf(stop, end), ShellInk.StringValue)
    }

    private fun heredoc(delimiter: String, stripTabs: Boolean, shell: Boolean, end: Int, depth: Int) {
        val body = at
        while (at < end) {
            val stop = lineEnd(end)
            val line = text.substring(at, stop).removeSuffix("\r")
            if ((if (stripTabs) line.trimStart('\t') else line) == delimiter) break
            at = minOf(end, stop + 1)
        }
        val close = at
        at = body
        if (shell) scan(close, depth + 1) else mark(close, ShellInk.StringValue)
        at = close
        mark(lineEnd(end), ShellInk.Operator)
    }
}
