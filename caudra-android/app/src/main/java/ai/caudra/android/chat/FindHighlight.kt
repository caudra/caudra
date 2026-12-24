package ai.caudra.android.chat

import androidx.compose.foundation.gestures.animateScrollBy
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.dp

internal const val MAX_HIGHLIGHTS = 256
internal const val READING_LINE = 0.3f
private const val MAX_FIND_PAGES = 4
private const val ROW_TINT_ALPHA = 0.45f
private const val SETTLE_FRAMES = 2
private val ROW_CORNER = 12.dp
internal val READING_MARGIN = 24.dp

internal val LocalFindHighlight = compositionLocalOf<FindHighlight?> { null }

internal class ConversationFind {
    var current by mutableStateOf<FindHighlight?>(null)
        private set

    fun highlight(key: String) = current?.takeIf { it.key == key }

    fun show(key: String?, needle: String) {
        val shown = current
        if (shown?.key == key && shown?.needle == needle) return
        current = key?.let { FindHighlight(it, needle) }
    }

    fun clear() {
        current = null
    }
}

internal class FindHighlight(val key: String, val needle: String) {
    private var row: LayoutCoordinates? = null
    private val hits = mutableListOf<TextHit>()

    fun place(coordinates: LayoutCoordinates) {
        row = coordinates
    }

    fun add(hit: TextHit) {
        hits += hit
    }

    fun remove(hit: TextHit) {
        hits -= hit
    }

    fun span(): ClosedFloatingPointRange<Float>? {
        val row = row?.takeIf { it.isAttached } ?: return null
        return hits.mapNotNull { it.within(row) }.minByOrNull { it.start }
    }
}

/** Where a match is in its row. The titles pinned above it cover the [covered] pixels before it. */
internal class TextHit(private val start: Int, private val covered: () -> Int) {
    private var coordinates: LayoutCoordinates? = null
    private var top = 0f
    private var bottom = 0f

    val place: (LayoutCoordinates) -> Unit = { coordinates = it }

    fun measure(layout: TextLayoutResult) {
        if (start >= layout.layoutInput.text.length) return
        val line = layout.getLineForOffset(start)
        top = layout.getLineTop(line)
        bottom = layout.getLineBottom(line)
    }

    fun within(row: LayoutCoordinates): ClosedFloatingPointRange<Float>? {
        val text = coordinates?.takeIf { it.isAttached } ?: return null
        val offset = row.localPositionOf(text, Offset.Zero).y
        return offset + top - covered()..offset + bottom
    }
}

internal class HighlightedText(val text: AnnotatedString, val modifier: Modifier, val measure: (TextLayoutResult) -> Unit)

internal fun matchRanges(text: String, needle: String): List<IntRange> {
    if (needle.isEmpty()) return emptyList()
    val ranges = mutableListOf<IntRange>()
    var at = text.indexOf(needle, ignoreCase = true)
    while (at >= 0 && ranges.size < MAX_HIGHLIGHTS) {
        ranges += at until at + needle.length
        at = text.indexOf(needle, at + needle.length, ignoreCase = true)
    }
    return ranges
}

internal fun pagesShowing(text: String, pages: Int, needle: String): Int {
    val at = text.indexOf(needle, ignoreCase = true)
    if (at < 0) return pages
    val end = at + needle.length
    var showing = pages
    while (markdownPage(text, showing).length < end) {
        if (showing >= MAX_FIND_PAGES) return pages
        showing++
    }
    return showing
}

@Composable
internal fun highlighted(text: AnnotatedString): HighlightedText? {
    val find = LocalFindHighlight.current ?: return null
    val ranges = remember(text.text, find.needle) { matchRanges(text.text, find.needle) }
    if (ranges.isEmpty()) return null
    val colors = MaterialTheme.colorScheme
    val marked = remember(text, ranges, colors.tertiaryContainer, colors.onTertiaryContainer) {
        val style = SpanStyle(color = colors.onTertiaryContainer, background = colors.tertiaryContainer)
        AnnotatedString.Builder(text).apply { ranges.forEach { addStyle(style, it.first, it.last + 1) } }.toAnnotatedString()
    }
    val place = LocalStickyPlace.current
    val hit = remember(find, ranges.first().first, place) { TextHit(ranges.first().first, place?.top ?: { 0 }) }
    DisposableEffect(find, hit) {
        find.add(hit)
        onDispose { find.remove(hit) }
    }
    return remember(marked, hit) { HighlightedText(marked, Modifier.onGloballyPositioned(hit.place), hit::measure) }
}

@Composable
internal fun Modifier.findRow(find: FindHighlight?): Modifier {
    if (find == null) return this
    val tint = MaterialTheme.colorScheme.secondaryContainer.copy(alpha = ROW_TINT_ALPHA)
    return drawBehind {
        val corner = ROW_CORNER.toPx()
        drawRoundRect(tint, cornerRadius = CornerRadius(corner, corner))
    }.onGloballyPositioned(find::place)
}

internal fun revealDelta(itemTop: Int, itemSize: Int, match: ClosedFloatingPointRange<Float>?, viewport: Int, margin: Int): Float {
    val bottom = viewport - margin
    if (itemSize <= bottom - margin) return when {
        itemTop < margin -> margin - itemTop
        itemTop + itemSize > bottom -> bottom - itemTop - itemSize
        else -> 0
    }.toFloat()
    if (match != null && itemTop + match.start >= margin && itemTop + match.endInclusive <= bottom) return 0f
    val top = viewport * READING_LINE - (match?.start ?: 0f)
    return top.coerceIn((bottom - itemSize).toFloat(), margin.toFloat()) - itemTop
}

internal suspend fun LazyListState.revealMatch(key: String, index: Int, find: ConversationFind, margin: Int, animate: Boolean) =
    revealItem(key, index, margin, animate) { find.highlight(key)?.span() }

internal suspend fun LazyListState.revealItem(
    key: Any, index: Int, margin: Int, animate: Boolean, alignTop: Boolean = false,
    span: () -> ClosedFloatingPointRange<Float>? = { null },
) {
    val visible = layoutInfo.visibleItemsInfo.any { it.key == key }
    if (!visible) scrollToItem(index)
    repeat(SETTLE_FRAMES) { withFrameNanos {} }
    val layout = layoutInfo
    val item = layout.visibleItemsInfo.firstOrNull { it.key == key } ?: return
    val viewport = layout.viewportEndOffset - layout.viewportStartOffset
    val top = if (layout.reverseLayout) layout.viewportEndOffset - item.offset - item.size else item.offset - layout.viewportStartOffset
    val delta = if (alignTop) (margin - top).toFloat() else revealDelta(top, item.size, span(), viewport, margin)
    if (delta == 0f) return
    val forward = if (layout.reverseLayout) delta else -delta
    if (animate && visible) animateScrollBy(forward) else scrollBy(forward)
}
