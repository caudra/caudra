package ai.caudra.android.chat

import java.net.URI
import java.net.URISyntaxException

private const val MAX_SPANS = 512
private const val MAX_URL = 2048
private val HEADING = Regex(""" {0,3}(#{1,6})[ \t]+(\S.*)""")
private val ITEM = Regex("""( *)([-*+]|\d{1,9}[.)])[ \t]+(\S.*)""")
private val RULE = Regex(""" {0,3}(?:-{3,}|_{3,}|\*{3,})[ \t]*""")
private val INLINE = Regex(
    listOf(
        """\\[\\`*_~\[\]]""",
        """``[^`\r\n]+``|`[^`\r\n]+`""",
        """!?\[([^\[\]\r\n]+)\]\(([^()\s]+)\)""",
        """<https?://[^<>\s]+>""",
        """(?<!\*)\*\*(?!\s)[^*\r\n]+(?<!\s)\*\*""",
        """(?<!\*)\*(?!\s)[^*\r\n]+(?<!\s)\*(?!\*)""",
        """(?<![\p{L}\p{N}_])__(?!\s)[^_\r\n]+(?<!\s)__(?![\p{L}\p{N}_])""",
        """(?<![\p{L}\p{N}_])_(?!\s)[^_\r\n]+(?<!\s)_(?![\p{L}\p{N}_])""",
        """~~(?!\s)[^~\r\n]+(?<!\s)~~""",
    ).joinToString("|"),
)

internal sealed interface Block {
    data class Prose(val text: String) : Block
    data class Heading(val text: String, val level: Int = 1) : Block
    data class Item(val marker: String, val text: String, val indent: Int) : Block
    data class Quote(val text: String) : Block
    data object Rule : Block
    data class Code(val language: String, val text: String) : Block
}

internal enum class Style { Plain, Bold, Italic, Strike, Code, Link, Image }

internal fun closeOpenBlocks(text: String): String {
    var fence = ""
    for (line in text.lineSequence()) {
        val trimmed = line.trim()
        if (fence.isNotEmpty()) {
            if (trimmed.startsWith(fence) && trimmed.all { it == fence[0] }) fence = ""
        } else if (trimmed.startsWith("```") || trimmed.startsWith("~~~") || trimmed == "$$") {
            fence = trimmed.takeWhile { it == trimmed[0] }
        }
    }
    return if (fence.isEmpty()) text else text + (if (text.endsWith('\n')) "" else "\n") + fence
}

internal data class Span(val text: String, val style: Style, val url: String? = null)

internal fun markdownPage(text: String, pages: Int): String {
    val page = cut(text, pages * SHOWN_CHARS)
    var lines = pages * SHOWN_LINES
    for (i in page.indices) {
        if (page[i] == '\r' || page[i] == '\n' && page.getOrNull(i - 1) != '\r') {
            if (--lines == 0) return page.substring(0, i)
        }
    }
    return page
}

internal fun blocks(markdown: String): List<Block> {
    val result = ArrayList<Block>()
    val body = StringBuilder()
    var fence = ""
    var language = ""
    fun endProse() {
        if (body.isNotEmpty()) result += Block.Prose(body.substring(0, body.lastIndex))
        body.clear()
    }
    fun endCode() {
        result += Block.Code(language, body.substring(0, body.lastIndex.coerceAtLeast(0)))
        body.clear()
        fence = ""
    }
    for (line in markdown.lineSequence()) {
        val trimmed = line.trimStart(' ')
        val indented = line.length - trimmed.length > 3
        if (fence.isNotEmpty()) {
            if (!indented && trimmed.startsWith(fence) && trimmed.trimEnd().all { it == fence[0] }) endCode()
            else body.appendLine(line)
            continue
        }
        if (!indented && (trimmed.startsWith("```") || trimmed.startsWith("~~~"))) {
            val marker = trimmed.takeWhile { it == trimmed[0] }
            val info = trimmed.drop(marker.length).trim()
            if (marker[0] != '`' || '`' !in info) {
                endProse()
                fence = marker
                language = info
                continue
            }
        }
        val heading = HEADING.matchEntire(line)
        val item = ITEM.matchEntire(line)
        when {
            line.isBlank() -> endProse()
            heading != null -> {
                val (marks, title) = heading.destructured
                endProse()
                result += Block.Heading(title, marks.length)
            }
            item != null -> {
                val (spaces, marker, content) = item.destructured
                endProse()
                result += Block.Item(marker, content, spaces.length)
            }
            !indented && trimmed.startsWith('>') -> {
                endProse()
                result += Block.Quote(trimmed.drop(1).removePrefix(" "))
            }
            RULE.matches(line) -> {
                endProse()
                result += Block.Rule
            }
            else -> body.appendLine(line)
        }
    }
    if (fence.isNotEmpty()) endCode() else endProse()
    return result
}

private fun externalUrl(value: String): Boolean {
    if (value.length > MAX_URL || value.any { it !in '!'..'~' }) return false
    val url = try {
        URI(value)
    } catch (_: URISyntaxException) {
        return false
    }
    return (url.scheme.equals("https", true) || url.scheme.equals("http", true)) &&
        url.host != null && url.rawUserInfo == null && url.rawQuery == null && url.rawFragment == null &&
        (url.port == -1 || url.port in 1..65535) && safeText(url.path) && "/remote-media/" !in url.path
}

internal fun spans(text: String): List<Span> {
    val result = ArrayList<Span>()
    var index = 0
    for (match in INLINE.findAll(text)) {
        if (result.size >= MAX_SPANS) break
        val token = match.value
        val span = when (token[0]) {
            '\\' -> Span(token.drop(1), Style.Plain)
            '!', '[', '<' -> {
                val url = match.groups[2]?.value ?: token.substring(1, token.lastIndex)
                val label = match.groups[1]?.value ?: url
                if (label.isBlank() || !safeText(label)) continue
                val image = token[0] == '!'
                val title = if (image) "Image: $label" else label
                when {
                    externalUrl(url) -> Span(title, Style.Link, url)
                    image -> localImageSource(url)?.let { Span(title, Style.Image, it) } ?: Span(title, Style.Italic)
                    else -> continue
                }
            }
            else -> {
                val width = if (token[0] == token[1]) 2 else 1
                val style = when (token[0]) {
                    '`' -> Style.Code
                    '~' -> Style.Strike
                    else -> if (width == 2) Style.Bold else Style.Italic
                }
                Span(token.substring(width, token.length - width), style)
            }
        }
        if (index < match.range.first) result += Span(text.substring(index, match.range.first), Style.Plain)
        result += span
        index = match.range.last + 1
    }
    if (index < text.length) result += Span(text.substring(index), Style.Plain)
    return result
}
