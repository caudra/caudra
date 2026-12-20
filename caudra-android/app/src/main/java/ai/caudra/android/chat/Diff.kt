package ai.caudra.android.chat

private const val MAX_DIFF_CHARS = 2 * 1024 * 1024
private const val MAX_DIFF_LINES = 20_000
private const val MAX_CELLS = 4_000_000L

internal enum class Change { Same, Added, Removed }

internal data class DiffLine(val change: Change, val text: String)

internal class Listing(val lines: Sequence<DiffLine>, val total: Int, val uncounted: Boolean)

private fun linesOf(text: String): List<String> = if (text.isEmpty()) emptyList() else text.removeSuffix("\n").split("\n")

private fun linesPast(text: String, cap: Int): Boolean = breaksUpTo(text, cap) >= cap

private fun lazyLines(text: String, change: Change): Sequence<DiffLine> = sequence {
    val end = if (text.endsWith("\n")) text.length - 1 else text.length
    var start = 0
    while (start <= end && text.isNotEmpty()) {
        val stop = text.indexOf('\n', start)
        val lineEnd = if (stop == -1) end else stop
        yield(DiffLine(change, text.substring(start, lineEnd)))
        start = lineEnd + 1
    }
}

private fun lineTotal(text: String): Pair<Int, Boolean> {
    val breaks = breaksUpTo(text, COUNTED_LINES)
    val total = if (text.isEmpty()) 0 else breaks + if (text.endsWith("\n")) 0 else 1
    return total to (breaks > COUNTED_LINES)
}

internal fun listing(before: String, after: String): Listing {
    val (removed, removedUncounted) = lineTotal(before)
    val (added, addedUncounted) = lineTotal(after)
    return Listing(lazyLines(before, Change.Removed) + lazyLines(after, Change.Added), removed + added, removedUncounted || addedUncounted)
}

internal fun lineDiff(before: String, after: String): Listing {
    if (before.isEmpty() || after.isEmpty() || before.length + after.length > MAX_DIFF_CHARS ||
        linesPast(before, MAX_DIFF_LINES) || linesPast(after, MAX_DIFF_LINES)
    ) return listing(before, after)
    val old = linesOf(before)
    val next = linesOf(after)
    if (old.size.toLong() * next.size > MAX_CELLS) return listing(before, after)
    val ids = HashMap<String, Int>()
    val oldIds = IntArray(old.size) { ids.getOrPut(old[it]) { ids.size } }
    val nextIds = IntArray(next.size) { ids.getOrPut(next[it]) { ids.size } }
    val width = next.size + 1
    val common = IntArray((old.size + 1) * width)
    for (i in old.indices.reversed()) for (j in next.indices.reversed()) {
        common[i * width + j] = if (oldIds[i] == nextIds[j]) common[(i + 1) * width + j + 1] + 1
        else maxOf(common[(i + 1) * width + j], common[i * width + j + 1])
    }
    val lines = ArrayList<DiffLine>()
    var i = 0
    var j = 0
    while (i < old.size || j < next.size) {
        when {
            i < old.size && j < next.size && oldIds[i] == nextIds[j] -> {
                lines += DiffLine(Change.Same, old[i++])
                j++
            }
            j == next.size || (i < old.size && common[(i + 1) * width + j] >= common[i * width + j + 1]) -> lines += DiffLine(Change.Removed, old[i++])
            else -> lines += DiffLine(Change.Added, next[j++])
        }
    }
    return Listing(lines.asSequence(), lines.size, false)
}
