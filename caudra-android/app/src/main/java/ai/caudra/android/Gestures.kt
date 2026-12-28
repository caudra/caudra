package ai.caudra.android

import android.view.MotionEvent
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animate
import androidx.compose.animation.core.spring
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.systemGestures
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Stable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.AbsoluteAlignment
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.PointerEvent
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.PointerInputChange
import androidx.compose.ui.input.pointer.PointerInputScope
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.input.pointer.util.VelocityTracker
import androidx.compose.ui.input.pointer.util.addPointerInputChange
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import kotlin.math.abs
import kotlin.math.roundToInt
import kotlin.math.sign
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

private val EDGE = 20.dp
private val VERTICAL = 28.dp
private val DRIFT = 16.dp
private val PULL = 48.dp
private val HINT_HEIGHT = 36.dp
private const val HINT_ALPHA = 0.9f
private const val SIDEWAYS_RATIO = 2f
private const val FLICK_SHARE = 0.4f
internal const val RESISTANCE = 0.2f
internal val FLICK = 500.dp

internal enum class EdgeTarget(val label: String) { Sessions("Sessions"), Projects("Projects"), Terminals("Terminals") }

internal data class EdgeStroke(
    val start: Offset,
    val right: Boolean,
    val time: Long,
    val moving: Boolean = false,
    val target: EdgeTarget? = null,
    val turn: Float = 0f,
) {
    fun inward(position: Offset) = if (right) start.x - position.x else position.x - start.x
}

internal class EdgeRules(
    private val left: Float,
    private val right: Float,
    private val vertical: Float,
    private val drift: Float,
    private val pull: Float,
    private val slop: Float,
    private val hold: Long,
) {
    fun begin(position: Offset, width: Float, time: Long): EdgeStroke? = when {
        position.x <= left -> EdgeStroke(position, false, time)
        position.x >= width - right -> EdgeStroke(position, true, time)
        else -> null
    }

    fun follow(stroke: EdgeStroke, position: Offset, time: Long): EdgeStroke? {
        if (stroke.target != null) return stroke
        val travel = position - stroke.start
        val moving = stroke.moving || travel.getDistance() > slop
        if (moving && !stroke.moving && time - stroke.time >= hold) return null
        if (abs(travel.x) > drift || (stroke.right && travel.y > drift)) return null
        if (abs(travel.y) < vertical) return stroke.copy(moving = moving)
        val target = when {
            stroke.right -> EdgeTarget.Terminals
            travel.y > 0 -> EdgeTarget.Projects
            else -> EdgeTarget.Sessions
        }
        return stroke.copy(moving = true, target = target, turn = stroke.inward(position))
    }

    fun ready(stroke: EdgeStroke, position: Offset): EdgeTarget? {
        val target = stroke.target ?: return null
        val along = if (target == EdgeTarget.Projects) position.y - stroke.start.y else stroke.start.y - position.y
        return target.takeIf { stroke.inward(position) - stroke.turn >= pull && along >= vertical - drift }
    }
}

internal data class EdgePreview(val target: EdgeTarget, val top: Float)

internal fun hintTop(y: Float, height: Float, hint: Float) = (y - hint / 2).coerceIn(0f, (height - hint).coerceAtLeast(0f))

@Composable
internal fun NavigationGestures(enabled: Boolean, sessions: () -> Unit, projects: () -> Unit, terminals: () -> Unit, content: @Composable () -> Unit) {
    val density = LocalDensity.current
    val direction = LocalLayoutDirection.current
    val system = WindowInsets.systemGestures
    val edge = with(density) { EDGE.toPx() }
    val left = system.getLeft(density, direction) + edge
    val right = system.getRight(density, direction) + edge
    val allowed by rememberUpdatedState(enabled)
    val open by rememberUpdatedState<(EdgeTarget) -> Unit> { target ->
        when (target) {
            EdgeTarget.Sessions -> sessions()
            EdgeTarget.Projects -> projects()
            EdgeTarget.Terminals -> terminals()
        }
    }
    val haptics = LocalHapticFeedback.current
    var preview by remember { mutableStateOf<EdgePreview?>(null) }
    Box(Modifier.pointerInput(left, right) {
        val rules = EdgeRules(left, right, VERTICAL.toPx(), DRIFT.toPx(), PULL.toPx(), viewConfiguration.touchSlop, viewConfiguration.longPressTimeoutMillis)
        val hint = HINT_HEIGHT.toPx()
        awaitEachGesture {
            val down = awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
            var stroke: EdgeStroke? = rules.begin(down.position, size.width.toFloat(), down.uptimeMillis)?.takeIf { allowed } ?: return@awaitEachGesture
            var claimed = false
            try {
                do {
                    val event = awaitPointerEvent(PointerEventPass.Initial)
                    val change = event.changes.singleOrNull()?.takeIf { it.id == down.id }
                    val current = stroke
                    var shown: EdgePreview? = null
                    when {
                        current == null -> Unit
                        change == null || !allowed -> stroke = null
                        !change.pressed -> {
                            stroke = null
                            if (claimed && event.lifted()) rules.ready(current, change.position)?.let(open)
                        }
                        else -> {
                            stroke = rules.follow(current, change.position, change.uptimeMillis)
                            shown = stroke?.let { rules.ready(it, change.position) }?.let { EdgePreview(it, hintTop(change.position.y, size.height.toFloat(), hint)) }
                            claimed = claimed || shown != null
                        }
                    }
                    if (claimed) event.changes.forEach(PointerInputChange::consume)
                    if (shown?.target != preview?.target) {
                        preview = shown
                        if (shown != null) haptics.performHapticFeedback(HapticFeedbackType.GestureThresholdActivate)
                    }
                } while (event.changes.any { it.pressed })
            } finally {
                preview = null
            }
        }
    }) {
        content()
        preview?.let { EdgeHint(it, Modifier.align(if (it.target == EdgeTarget.Terminals) AbsoluteAlignment.TopRight else AbsoluteAlignment.TopLeft)) }
    }
}

@Composable
private fun EdgeHint(preview: EdgePreview, modifier: Modifier) {
    val colors = MaterialTheme.colorScheme
    Box(modifier.offset { IntOffset(0, preview.top.roundToInt()) }.padding(horizontal = EDGE).height(HINT_HEIGHT)
        .background(colors.inverseSurface.copy(alpha = HINT_ALPHA), CircleShape).padding(horizontal = 12.dp)
        .semantics { liveRegion = LiveRegionMode.Polite }, contentAlignment = Alignment.Center) {
        Text(preview.target.label, color = colors.inverseOnSurface, style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.Medium)
    }
}

private fun PointerEvent.lifted() = motionEvent?.actionMasked == MotionEvent.ACTION_UP

internal enum class SideClaim { Wait, Claim, Yield }

internal fun sideClaim(travel: Offset, slop: Float) = when {
    abs(travel.x) > slop && abs(travel.x) > SIDEWAYS_RATIO * abs(travel.y) -> SideClaim.Claim
    abs(travel.y) > slop -> SideClaim.Yield
    else -> SideClaim.Wait
}

/** Follows a finger sideways. [end] gets the speed it let go with, or null where something else took the touch. */
internal suspend fun PointerInputScope.detectSideSwipe(drag: (Float) -> Unit, start: (Float) -> Unit = {}, end: (velocity: Float?) -> Unit) = awaitEachGesture {
    val down = awaitFirstDown(requireUnconsumed = false)
    val speed = VelocityTracker().apply { addPointerInputChange(down) }
    var travel = Offset.Zero
    while (true) {
        val change = awaitPointerEvent().changes.singleOrNull()?.takeIf { it.id == down.id } ?: return@awaitEachGesture
        if (!change.pressed || change.isConsumed) return@awaitEachGesture
        speed.addPointerInputChange(change)
        travel += change.positionChange()
        when (sideClaim(travel, viewConfiguration.touchSlop)) {
            SideClaim.Wait -> continue
            SideClaim.Yield -> return@awaitEachGesture
            SideClaim.Claim -> {
                change.consume()
                start(down.position.y)
                drag(travel.x)
                break
            }
        }
    }
    while (true) {
        val event = awaitPointerEvent()
        val change = event.changes.singleOrNull()?.takeIf { it.id == down.id }
        if (change == null || change.isConsumed) return@awaitEachGesture end(null)
        speed.addPointerInputChange(change)
        if (!change.pressed) return@awaitEachGesture end(if (event.lifted()) speed.calculateVelocity().x else null)
        drag(change.positionChange().x)
        change.consume()
    }
}

/** Scrolls sideways only while something is cut off, so that the row under it still gets the swipe otherwise. */
@Composable
internal fun Modifier.sideScroll(): Modifier {
    val scroll = rememberScrollState()
    val wide by remember(scroll) { derivedStateOf { scroll.maxValue > 0 } }
    return horizontalScroll(scroll, enabled = wide)
}

@Stable
internal class Slide(private val scope: CoroutineScope) {
    var offset by mutableFloatStateOf(0f)
        private set
    private var settling: Job? = null

    fun move(to: Float) {
        settling?.cancel()
        offset = to
    }

    fun settle(to: Float, velocity: Float = 0f) {
        settling?.cancel()
        settling = scope.launch {
            animate(offset, to, velocity, animationSpec = spring(Spring.DampingRatioNoBouncy, Spring.StiffnessMedium)) { value, _ -> offset = value }
        }
    }
}

@Composable
internal fun rememberSlide(): Slide {
    val scope = rememberCoroutineScope()
    return remember { Slide(scope) }
}

internal enum class SwipeSide { Left, Right }

internal fun swipeShown(travel: Float, left: Boolean, right: Boolean) =
    if ((travel < 0 && !left) || (travel > 0 && !right)) travel * RESISTANCE else travel

/** The side a swipe chooses. A flick needs only part of the [distance], and a finger that moves back when it lets go chooses none. */
internal fun swipeSide(travel: Float, velocity: Float, distance: Float, flick: Float, left: Boolean, right: Boolean): SwipeSide? {
    val side = if (travel < 0) SwipeSide.Left.takeIf { left } else SwipeSide.Right.takeIf { right }
    val onward = velocity * travel.sign
    return side.takeIf { if (abs(travel) >= distance) onward > -flick else onward >= flick && abs(travel) >= distance * FLICK_SHARE }
}
