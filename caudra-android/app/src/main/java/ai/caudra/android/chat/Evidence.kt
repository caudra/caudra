package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject

private const val MAX_SAFE_INTEGER = 9_007_199_254_740_991.0
private const val TAB = 0x09
private const val LINE_FEED = 0x0a
private const val C0_END = 0x1f
private const val DELETE = 0x7f
private const val C1_END = 0x9f
private const val SPACE = 0x20
private const val HEX_DIGITS = 4
private const val INDENT = "  "
private const val BRAILLE_BLANK = '\u2800'
private const val UNICODE_ESCAPE = "\\u%04x"
private val DEFAULT_IGNORABLE = listOf(
    0x00ad..0x00ad, 0x034f..0x034f, 0x061c..0x061c, 0x115f..0x1160, 0x17b4..0x17b5, 0x180b..0x180f,
    0x200b..0x200f, 0x202a..0x202e, 0x2060..0x206f, 0x3164..0x3164, 0xfe00..0xfe0f, 0xfeff..0xfeff,
    0xffa0..0xffa0, 0xfff0..0xfff8, 0x1bca0..0x1bca3, 0x1d173..0x1d17a, 0xe0000..0xe0fff,
)
private val JS_SPACES = setOf(
    '\t', '\n', '\u000b', '\u000c', '\r', ' ', '\u00a0', '\u1680', '\u2028', '\u2029', '\u202f', '\u205f', '\u3000', '\ufeff',
) + ('\u2000'..'\u200a')

private fun hidden(codePoint: Int): Boolean {
    val type = Character.getType(codePoint).toByte()
    return type == Character.FORMAT || type == Character.LINE_SEPARATOR || type == Character.PARAGRAPH_SEPARATOR ||
        DEFAULT_IGNORABLE.any { codePoint in it }
}

internal fun safeText(text: String): Boolean = text.codePoints().noneMatch { Character.getType(it).toByte() == Character.CONTROL || hidden(it) }

internal fun safeBlock(text: String): Boolean = text.codePoints().noneMatch {
    (it in 0..C0_END && it != TAB && it != LINE_FEED) || it in DELETE..C1_END || hidden(it)
}

internal fun safePreview(value: Any?): Boolean = when (value) {
    null, JSONObject.NULL, is Boolean -> true
    is String -> safeText(value)
    is Number -> safeNumber(value)
    is JSONObject -> value.keys().asSequence().all { safeText(it) && safePreview(value.opt(it)) }
    is JSONArray -> (0 until value.length()).all { safePreview(value.opt(it)) }
    else -> false
}

private fun safeNumber(number: Number): Boolean {
    val value = number.toDouble()
    return value.isInfinite() || value.isNaN() || value != Math.floor(value) || kotlin.math.abs(value) <= MAX_SAFE_INTEGER
}

internal fun jsBlank(line: String): Boolean = line.all { it in JS_SPACES || it == BRAILLE_BLANK }

internal fun jsQuote(text: String): String = buildString {
    append('"')
    for ((index, char) in text.withIndex()) {
        when (char) {
            '"' -> append("\\\"")
            '\\' -> append("\\\\")
            '\b' -> append("\\b")
            '\u000c' -> append("\\f")
            '\n' -> append("\\n")
            '\r' -> append("\\r")
            '\t' -> append("\\t")
            else -> if (char.code < SPACE || (char.isSurrogate() && !paired(text, index))) append(UNICODE_ESCAPE.format(char.code)) else append(char)
        }
    }
    append('"')
}

private fun paired(text: String, index: Int): Boolean =
    if (text[index].isHighSurrogate()) index + 1 < text.length && text[index + 1].isLowSurrogate()
    else index > 0 && text[index - 1].isHighSurrogate()

internal fun jsNumber(number: Number): String {
    val value = number.toDouble()
    return when {
        number is Int || number is Long -> number.toString()
        value == Math.floor(value) && kotlin.math.abs(value) < 1e21 -> value.toLong().toString()
        else -> value.toString()
    }
}

internal fun jsStringify(value: Any?, depth: Int = 0): String {
    val inner = INDENT.repeat(depth + 1)
    val outer = INDENT.repeat(depth)
    return when (value) {
        null, JSONObject.NULL -> "null"
        is String -> jsQuote(value)
        is Number -> jsNumber(value)
        is Boolean -> value.toString()
        is JSONObject -> if (value.length() == 0) "{}" else value.keys().asSequence()
            .joinToString(",\n", "{\n", "\n$outer}") { "$inner${jsQuote(it)}: ${jsStringify(value.opt(it), depth + 1)}" }
        is JSONArray -> if (value.length() == 0) "[]" else (0 until value.length())
            .joinToString(",\n", "[\n", "\n$outer]") { "$inner${jsStringify(value.opt(it), depth + 1)}" }
        else -> jsQuote(value.toString())
    }
}

internal fun strictJson(text: String): Boolean = StrictJson(text).valid()

private class StrictJson(private val text: String) {
    private var at = 0

    fun valid(): Boolean = value() && space() == text.length

    private fun space(): Int {
        while (at < text.length && text[at] in " \t\n\r") at++
        return at
    }

    private fun value(): Boolean {
        space()
        if (at >= text.length) return false
        return when (text[at]) {
            '{' -> obj()
            '[' -> array()
            '"' -> string()
            't' -> word("true")
            'f' -> word("false")
            'n' -> word("null")
            else -> number()
        }
    }

    private fun word(literal: String): Boolean = text.startsWith(literal, at).also { if (it) at += literal.length }

    private fun obj(): Boolean {
        at++
        if (space() < text.length && text[at] == '}') return true.also { at++ }
        while (true) {
            space()
            if (at >= text.length || text[at] != '"' || !string()) return false
            if (space() >= text.length || text[at] != ':') return false
            at++
            if (!value()) return false
            if (space() >= text.length) return false
            when (text[at++]) {
                ',' -> continue
                '}' -> return true
                else -> return false
            }
        }
    }

    private fun array(): Boolean {
        at++
        if (space() < text.length && text[at] == ']') return true.also { at++ }
        while (true) {
            if (!value()) return false
            if (space() >= text.length) return false
            when (text[at++]) {
                ',' -> continue
                ']' -> return true
                else -> return false
            }
        }
    }

    private fun string(): Boolean {
        at++
        while (at < text.length) {
            val char = text[at++]
            when {
                char == '"' -> return true
                char.code < 0x20 -> return false
                char == '\\' -> {
                    if (at >= text.length) return false
                    when (text[at++]) {
                        '"', '\\', '/', 'b', 'f', 'n', 'r', 't' -> Unit
                        'u' -> {
                            if (at + HEX_DIGITS > text.length || !text.substring(at, at + HEX_DIGITS).all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }) return false
                            at += HEX_DIGITS
                        }
                        else -> return false
                    }
                }
            }
        }
        return false
    }

    private fun number(): Boolean {
        val start = at
        if (at < text.length && text[at] == '-') at++
        if (at >= text.length) return false
        if (text[at] == '0') at++ else if (text[at] in '1'..'9') digits() else return false
        if (at < text.length && text[at] == '.') {
            at++
            if (!digits()) return false
        }
        if (at < text.length && text[at] in "eE") {
            at++
            if (at < text.length && text[at] in "+-") at++
            if (!digits()) return false
        }
        return at > start
    }

    private fun digits(): Boolean {
        val start = at
        while (at < text.length && text[at] in '0'..'9') at++
        return at > start
    }
}
