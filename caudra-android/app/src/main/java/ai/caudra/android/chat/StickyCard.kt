package ai.caudra.android.chat

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import kotlin.math.roundToInt

internal val LocalStickyPlace = compositionLocalOf<StickyPlace?> { null }

/** Where a card's title pins: on the bottom-anchored list [viewport] shows, below the [top] that the titles around it take up. */
internal class StickyPlace(val viewport: StickyViewport, val top: () -> Int = { 0 })

internal class StickyViewport(private val list: LazyListState) {
    var coordinates: LayoutCoordinates? = null
    val height get() = coordinates?.size?.height ?: 0

    fun position(card: LayoutCoordinates): Int? = coordinates?.takeIf { it.isAttached && card.isAttached }?.localPositionOf(card, Offset.Zero)?.y?.roundToInt()

    /** Leaves a title at [y] where it is once its card, whose top is [shift] above it, gets [lost] pixels shorter. */
    fun hold(y: Int, shift: Int, lost: Int) {
        val layout = list.layoutInfo
        val fromEnd = layout.viewportSize.height - y - 1
        val row = layout.visibleItemsInfo.firstOrNull { fromEnd in it.offset until it.offset + it.size } ?: return
        list.requestScrollToItem(row.index, shift - lost - row.offset)
    }
}

private class StickyTitle {
    var height by mutableIntStateOf(0)
    var shift by mutableIntStateOf(0)
    var y: Int? = null
    var lost = 0
    var closed: Int? = null
}

/** A card whose [title] stays in sight while its [body] scrolls past, unless pinned titles would cover half the list. The
 * title calls `fold` before it closes the card. */
@Composable
internal fun StickyCard(
    open: Boolean, ground: Color, modifier: Modifier = Modifier, gap: Dp = 0.dp,
    title: @Composable (fold: () -> Unit) -> Unit, body: @Composable () -> Unit,
) {
    val place = LocalStickyPlace.current
    val head = remember { StickyTitle() }
    val inner = remember(place) { place?.let { outer -> StickyPlace(outer.viewport) { outer.top() + head.height } } }
    val edge = MaterialTheme.colorScheme.outlineVariant
    Layout({
        Box(Modifier.drawWithContent {
            drawContent()
            if (head.shift > 0) drawLine(edge, Offset(0f, size.height), Offset(size.width, size.height), 1.dp.toPx())
        }.background(ground).pointerInput(Unit) {}) {
            title { head.y?.let { place?.viewport?.hold(it + head.shift, head.shift, head.lost) } }
        }
        if (open) CompositionLocalProvider(LocalStickyPlace provides inner) { Column { body() } }
    }, modifier) { measurables, constraints ->
        val loose = constraints.copy(minHeight = 0)
        val pinned = measurables.first().measure(loose)
        val rest = measurables.getOrNull(1)?.measure(loose)
        val start = pinned.height + if (rest == null) 0 else gap.roundToPx()
        val height = start + (rest?.height ?: 0)
        if (rest == null) head.closed = pinned.height
        head.lost = height - (head.closed ?: pinned.height)
        layout(maxOf(pinned.width, rest?.width ?: 0), height) {
            val y = if (place == null) null else coordinates?.let(place.viewport::position)
            val top = place?.top() ?: 0
            val pins = place != null && (top + pinned.height) * 2 <= place.viewport.height
            val shift = if (y != null && pins) (top - y).coerceIn(0, height - pinned.height) else 0
            head.y = y
            head.height = if (pins) pinned.height else 0
            head.shift = shift
            rest?.placeRelative(0, start)
            pinned.placeRelative(0, shift, zIndex = 1f)
        }
    }
}
