package ai.caudra.android

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp

private val MIN_LIST = 300.dp
private val MIN_CHAT = 400.dp
private val DIVIDER = 48.dp
private val RAIL = 80.dp
private val DEFAULT_LIST = 380.dp
private val RESIZE_STEP = 48.dp

@Composable
internal fun RowScope.SessionPane(split: Boolean, window: Dp, content: @Composable ColumnScope.() -> Unit) {
    var preferred by rememberSaveable { mutableFloatStateOf(DEFAULT_LIST.value) }
    var collapsed by rememberSaveable { mutableStateOf(false) }
    val limit = (window - MIN_CHAT - DIVIDER - RAIL).coerceAtLeast(MIN_LIST)
    val width = preferred.dp.coerceIn(MIN_LIST, limit)
    if (!split || !collapsed) {
        Column(if (split) Modifier.width(width).fillMaxHeight() else Modifier.weight(1f).fillMaxSize(), content = content)
    }
    if (!split) return
    val density = LocalDensity.current
    val drag = rememberDraggableState { delta ->
        val change = with(density) { delta.toDp() }
        if (collapsed && change > 0.dp) {
            collapsed = false
            preferred = MIN_LIST.value
        } else if (!collapsed) {
            preferred = (preferred.dp.coerceAtMost(limit) + change).coerceIn(0.dp, limit).value
        }
    }
    val label = if (collapsed) "Show session list" else "Hide session list"
    Box(Modifier.width(DIVIDER).fillMaxHeight().draggable(drag, Orientation.Horizontal,
        reverseDirection = LocalLayoutDirection.current == LayoutDirection.Rtl,
        onDragStopped = {
            if (preferred.dp < MIN_LIST - RESIZE_STEP) collapsed = true
            preferred = preferred.coerceAtLeast(MIN_LIST.value)
        }), contentAlignment = Alignment.Center) {
        Box(Modifier.width(1.dp).fillMaxHeight().background(MaterialTheme.colorScheme.outlineVariant))
        Box(Modifier.width(DIVIDER).height(64.dp)
            .clickable(role = Role.Button) { collapsed = !collapsed }.semantics {
                if (!collapsed) customActions = buildList {
                    if (width > MIN_LIST) add(CustomAccessibilityAction("Narrow session list") {
                        preferred = (width - RESIZE_STEP).coerceAtLeast(MIN_LIST).value
                        true
                    })
                    if (width < limit) add(CustomAccessibilityAction("Widen session list") {
                        preferred = (width + RESIZE_STEP).coerceAtMost(limit).value
                        true
                    })
                }
            }, contentAlignment = Alignment.Center) {
            Icon(if (collapsed) Icons.AutoMirrored.Rounded.KeyboardArrowRight else Icons.AutoMirrored.Rounded.KeyboardArrowLeft,
                label, Modifier.height(56.dp).background(MaterialTheme.colorScheme.surfaceContainerHigh, CircleShape))
        }
    }
}
