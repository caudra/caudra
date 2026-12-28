package ai.caudra.android

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.AbsoluteAlignment
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.RectangleShape
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.unit.dp
import kotlin.math.sign

private val SWIPE_DISTANCE = 96.dp

internal class SwipeAction(val label: String, val icon: ImageVector, val run: () -> Unit)

/** A list row that a swipe acts on. The side without an action gives a little and springs back. */
@Composable
internal fun SwipeRow(left: SwipeAction?, right: SwipeAction?, modifier: Modifier = Modifier, shape: Shape = RectangleShape, content: @Composable () -> Unit) {
    val slide = rememberSlide()
    val distance = with(LocalDensity.current) { SWIPE_DISTANCE.toPx() }
    val actions by rememberUpdatedState(left to right)
    fun chosen(velocity: Float, flick: Float) = swipeSide(slide.offset, velocity, distance, flick, actions.first != null, actions.second != null)
    val side by remember { derivedStateOf { slide.offset.sign } }
    val armed by remember(distance) { derivedStateOf { chosen(0f, Float.MAX_VALUE) != null } }
    val haptics = LocalHapticFeedback.current
    LaunchedEffect(armed) { if (armed) haptics.performHapticFeedback(HapticFeedbackType.GestureThresholdActivate) }
    val colors = MaterialTheme.colorScheme
    Box(modifier.clip(shape)) {
        (if (side < 0) left else if (side > 0) right else null)?.let { action ->
            Row(Modifier.matchParentSize().background(if (armed) colors.primaryContainer else colors.surfaceContainer).clearAndSetSemantics {}
                .padding(horizontal = 16.dp), Arrangement.spacedBy(8.dp, if (side < 0) AbsoluteAlignment.Right else AbsoluteAlignment.Left), Alignment.CenterVertically) {
                val tint = if (armed) colors.onPrimaryContainer else colors.onSurfaceVariant
                Icon(action.icon, null, Modifier.size(20.dp), tint)
                Text(action.label, color = tint, style = MaterialTheme.typography.labelLarge)
            }
        }
        val swipes = left != null || right != null
        Box(Modifier.graphicsLayer { translationX = swipeShown(slide.offset, left != null, right != null) }
            .then(if (swipes) Modifier.background(colors.surface, shape).pointerInput(distance) {
                detectSideSwipe({ slide.move(slide.offset + it) }) { velocity ->
                    val (leftAction, rightAction) = actions
                    val choice = velocity?.let { chosen(it, FLICK.toPx()) }
                    slide.settle(0f, velocity ?: 0f)
                    when (choice) {
                        SwipeSide.Left -> leftAction?.run?.invoke()
                        SwipeSide.Right -> rightAction?.run?.invoke()
                        null -> Unit
                    }
                }
            } else Modifier)) { content() }
    }
}
