package ai.caudra.android.chat

internal const val SHOWN_LINES = 500
internal const val SHOWN_CHARS = 64 * 1024
internal const val COUNTED_LINES = 100_000
private const val HIGH_SURROGATE_START = 0xd800
private const val HIGH_SURROGATE_END = 0xdbff

internal data class Clipped<T>(val shown: T, val hidden: Int, val uncounted: Boolean) {
    val uncut: Boolean get() = hidden == 0 && !uncounted
}

internal fun cut(text: String, length: Int): String {
    if (length >= text.length) return text
    val last = text[length - 1].code
    return text.substring(0, if (last in HIGH_SURROGATE_START..HIGH_SURROGATE_END) length - 1 else length)
}

internal fun breaksUpTo(text: String, cap: Int, from: Int = 0): Int {
    var count = 0
    var at = text.indexOf('\n', from)
    while (at != -1 && count <= cap) {
        count++
        at = text.indexOf('\n', at + 1)
    }
    return count
}

internal fun clipText(text: String): Clipped<String> {
    val shown = cut(text, SHOWN_CHARS).split("\n").take(SHOWN_LINES).joinToString("\n")
    if (shown.length == text.length) return Clipped(shown, 0, false)
    val cutShort = text[shown.length] != '\n'
    val breaks = breaksUpTo(text, COUNTED_LINES, shown.length)
    return Clipped(shown, minOf(breaks, COUNTED_LINES) + if (cutShort) 1 else 0, breaks > COUNTED_LINES)
}

internal fun clipLines(listing: Listing): Clipped<List<DiffLine>> {
    val shown = ArrayList<DiffLine>()
    var chars = SHOWN_CHARS
    var cutLines = 0
    val reading = listing.lines.iterator()
    var done = !reading.hasNext()
    while (!done && shown.size < SHOWN_LINES && chars > 0) {
        val line = reading.next()
        val cutShort = line.text.length > chars
        shown += if (cutShort) line.copy(text = cut(line.text, chars)) else line
        if (cutShort) cutLines++
        chars -= minOf(line.text.length, chars) + 1
        done = !reading.hasNext()
    }
    if (done && cutLines == 0) return Clipped(shown, 0, false)
    return Clipped(shown, maxOf(listing.total - shown.size + cutLines, 0), listing.uncounted)
}
