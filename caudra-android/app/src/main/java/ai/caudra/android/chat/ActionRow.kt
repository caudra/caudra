package ai.caudra.android.chat

import ai.caudra.android.FLICK
import ai.caudra.android.RESISTANCE
import ai.caudra.android.Slide
import ai.caudra.android.SwipeSide
import ai.caudra.android.detectSideSwipe
import ai.caudra.android.hintTop
import ai.caudra.android.rememberSlide
import ai.caudra.android.swipeShown
import ai.caudra.android.swipeSide
import androidx.compose.foundation.background
import androidx.compose.foundation.focusable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.absoluteOffset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.FormatQuote
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.MenuDefaults
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.AbsoluteAlignment
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.isShiftPressed
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Popup
import androidx.compose.ui.window.PopupPositionProvider
import androidx.compose.ui.window.PopupProperties
import kotlin.math.roundToInt

internal const val QUOTE = "Quote in composer"
private val SWIPE_DISTANCE = 64.dp
private val HINT_SIZE = 40.dp
private val PANEL_MARGIN = 12.dp
private val GUTTER = 20.dp
private val WINDOW_MARGIN = 48.dp

/** A row of a conversation. A swipe to the left pulls in the panel with its actions, and one to the right quotes it. */
@Composable
internal fun ActionRow(
    label: String?, details: Pair<String, () -> Unit>?, quote: (() -> Unit)?, inPager: Boolean,
    actions: @Composable ColumnScope.(close: () -> Unit) -> Unit, content: @Composable () -> Unit,
) {
    val row = rememberSlide()
    val panel = rememberSlide()
    val distance = with(LocalDensity.current) { SWIPE_DISTANCE.toPx() }
    val quoting by rememberUpdatedState(quote)
    var open by remember { mutableStateOf(false) }
    var width by remember { mutableIntStateOf(0) }
    var at by remember { mutableFloatStateOf(0f) }
    var top by remember { mutableIntStateOf(0) }
    fun chosen(velocity: Float, flick: Float) = swipeSide(row.offset, velocity, distance, flick, left = true, right = quoting != null)
    val armed by remember(distance) { derivedStateOf { chosen(0f, Float.MAX_VALUE) != null } }
    val pulled by remember { derivedStateOf { panel.offset > 0f } }
    val quotes by remember { derivedStateOf { row.offset > 0f && quoting != null } }
    val haptics = LocalHapticFeedback.current
    LaunchedEffect(armed) { if (armed) haptics.performHapticFeedback(HapticFeedbackType.GestureThresholdActivate) }
    fun show(): Boolean {
        open = true
        panel.settle(width.toFloat())
        return true
    }
    fun close() {
        open = false
        panel.settle(0f)
    }
    val reachable = if (label == null) Modifier else Modifier.semantics {
        customActions = buildList {
            add(CustomAccessibilityAction("$label actions", ::show))
            quote?.let { add(CustomAccessibilityAction(QUOTE) { it(); true }) }
            details?.let { (name, run) -> add(CustomAccessibilityAction(name) { run(); true }) }
        }
    }.onKeyEvent {
        it.type == KeyEventType.KeyDown && (it.key == Key.Menu || (it.isShiftPressed && it.key == Key.F10)) && show()
    }.focusable()
    Box(Modifier.clipToBounds().then(reachable)) {
        if (quotes) QuoteHint(armed, Modifier.align(AbsoluteAlignment.TopLeft).absoluteOffset { IntOffset(0, top) }
            .graphicsLayer { alpha = (row.offset / distance).coerceAtMost(1f) })
        if (pulled || open) ActionPanel(panel, open, at, ::close, { size -> width = size; if (open) panel.settle(size.toFloat()) }) { actions(::close) }
        Box(Modifier.graphicsLayer { translationX = eased(swipeShown(row.offset, left = true, right = quoting != null), distance) }
            .background(MaterialTheme.colorScheme.background)
            .then(if (label != null) Modifier.pointerInput(distance, inPager) {
                if (inPager) return@pointerInput detectTapGestures(onLongPress = { at = it.y; show() })
                detectSideSwipe({
                    row.move(row.offset + it)
                    panel.move(-row.offset.coerceAtMost(0f))
                }, { y ->
                    at = y
                    top = hintTop(y, size.height.toFloat(), HINT_SIZE.toPx()).roundToInt()
                }) { velocity ->
                    val side = velocity?.let { chosen(it, FLICK.toPx()) }
                    row.settle(0f, velocity ?: 0f)
                    open = side == SwipeSide.Left
                    panel.settle(if (open) width.toFloat() else 0f, -(velocity ?: 0f))
                    if (side == SwipeSide.Right) quoting?.invoke()
                }
            } else Modifier)) { content() }
    }
}

/** Past [distance] the row lags behind the finger, which has nothing more to gain there. */
private fun eased(travel: Float, distance: Float): Float {
    val near = travel.coerceIn(-distance, distance)
    return near + (travel - near) * RESISTANCE
}

@Composable
private fun QuoteHint(armed: Boolean, modifier: Modifier) {
    val colors = MaterialTheme.colorScheme
    Box(modifier.size(HINT_SIZE).background(if (armed) colors.primaryContainer else colors.surfaceContainer, CircleShape).clearAndSetSemantics {}, Alignment.Center) {
        Icon(Icons.Rounded.FormatQuote, null, Modifier.size(20.dp), if (armed) colors.onPrimaryContainer else colors.onSurfaceVariant)
    }
}

/** The panel sits where it opens and is drawn as far in from the right as [slide] says. */
@Composable
private fun ActionPanel(slide: Slide, open: Boolean, at: Float, close: () -> Unit, measured: (Int) -> Unit, content: @Composable ColumnScope.() -> Unit) {
    val density = LocalDensity.current
    val position = remember(at, density) { PanelPosition(at, density) }
    Popup(position, close, PopupProperties(focusable = open)) {
        Surface(
            Modifier.graphicsLayer { translationX = (size.width - slide.offset).coerceAtLeast(0f) }.onSizeChanged { measured(it.width) }
                .padding(PANEL_MARGIN).then(if (open) Modifier else Modifier.clearAndSetSemantics {}),
            shape = RoundedCornerShape(16.dp), color = MenuDefaults.containerColor, shadowElevation = MenuDefaults.ShadowElevation,
        ) {
            Column(Modifier.padding(vertical = 8.dp).width(IntrinsicSize.Max).verticalScroll(rememberScrollState()), content = content)
        }
    }
}

private class PanelPosition(private val at: Float, private val density: Density) : PopupPositionProvider {
    override fun calculatePosition(anchorBounds: IntRect, windowSize: IntSize, layoutDirection: LayoutDirection, popupContentSize: IntSize) = with(density) {
        val right = minOf(anchorBounds.right + GUTTER.roundToPx(), windowSize.width)
        val margin = WINDOW_MARGIN.roundToPx()
        val lowest = (windowSize.height - margin - popupContentSize.height).coerceAtLeast(margin)
        IntOffset(right - popupContentSize.width, (anchorBounds.top + at.roundToInt() - popupContentSize.height / 2).coerceIn(margin, lowest))
    }
}
