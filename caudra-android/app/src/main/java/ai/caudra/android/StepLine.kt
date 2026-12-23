package ai.caudra.android

import ai.caudra.android.chat.Prefill
import ai.caudra.android.chat.PrefillBar
import ai.caudra.android.chat.READING_PROMPT
import ai.caudra.android.chat.RequestWait
import ai.caudra.android.chat.WaitActions
import ai.caudra.android.chat.WaitDetails
import ai.caudra.android.chat.TodoState
import ai.caudra.android.chat.previewText
import ai.caudra.android.chat.waitWords
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.flow.first

internal const val LARGE_TEXT = 1.5f
private val PITCH = 16.dp
private const val MAX_MARKS = 12
private const val STEP_HEIGHT = 64

@Composable
internal fun StepLine(progress: TodoProgress, prefill: Prefill? = null, wait: RequestWait? = null, actions: WaitActions? = null) {
    val current = progress.current ?: return
    val label = previewText(if (current.state == TodoState.Active) current.text else "Next: ${current.text}")
    val count = "${progress.done} of ${progress.total} done"
    val large = LocalDensity.current.fontScale >= LARGE_TEXT
    val waiting = waitWords(wait)
    var expanded by remember { mutableStateOf(false) }
    Row(Modifier.fillMaxWidth().clickable(role = Role.Button, onClickLabel = "Show steps") { expanded = true }
        .clearAndSetSemantics { contentDescription = listOfNotNull(prefill?.let { "$READING_PROMPT, ${it.milestone}%" } ?: waiting?.stands, count, label).joinToString(". ") }.heightIn(min = 48.dp).padding(vertical = 4.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(label, style = MaterialTheme.typography.bodyMedium, maxLines = if (large) 3 else 2, overflow = TextOverflow.Ellipsis)
            if (prefill != null) Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                PrefillBar(prefill, Modifier.weight(1f))
                Text("$READING_PROMPT · ${prefill.percent}%", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            } else if (waiting != null) {
                Text("${waiting.stands} · ${waiting.time}", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            } else if (progress.total > 1) Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                if (!large) Marks(progress, Modifier.weight(1f, fill = false))
                Text("${progress.done}/${progress.total}", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary)
            }
        }
        Icon(Icons.Rounded.ExpandMore, null, Modifier.size(20.dp))
    }
    if (expanded) Steps(progress, prefill, { close -> if (prefill == null && waiting != null) WaitDetails(waiting, wait?.model, actions, close) }) { expanded = false }
}

@Composable
private fun Marks(progress: TodoProgress, modifier: Modifier) {
    val accent = MaterialTheme.colorScheme.primary
    val quiet = MaterialTheme.colorScheme.onSurfaceVariant
    Canvas(modifier.width(PITCH * progress.total.coerceAtMost(MAX_MARKS)).height(14.dp)) {
        val pitch = PITCH.toPx()
        val slots = (size.width / pitch).toInt()
        if (slots < 3 && slots < progress.total) return@Canvas
        val range = progress.window(slots)
        val before = range.first + progress.first > 0
        val after = range.last + progress.first < progress.total - 1
        val radius = 4.dp.toPx()
        val stroke = Stroke(1.5.dp.toPx())
        scale(if (layoutDirection == LayoutDirection.Rtl) -1f else 1f, 1f) {
            var x = pitch / 2
            fun compressed() {
                for (offset in -1..1) drawCircle(quiet, radius / 3, Offset(x + offset * radius, center.y))
            }
            if (before) { compressed(); x += pitch }
            for (index in range) {
                val point = Offset(x, center.y)
                val state = progress.items[index].state
                if (index < range.last) {
                    drawLine(if (state == TodoState.Done) accent else quiet.copy(alpha = .45f),
                        Offset(x + radius, center.y), Offset(x + pitch - radius, center.y), stroke.width)
                }
                if (index + progress.first == progress.focus) {
                    drawCircle(accent, radius * 1.35f, point, style = stroke)
                    drawCircle(accent, radius * .65f, point)
                } else if (state == TodoState.Done) drawCircle(accent, radius, point)
                else {
                    drawCircle(quiet, radius, point, style = stroke)
                    if (state == TodoState.Cancelled) {
                        val slash = Offset(radius, -radius)
                        drawLine(quiet, point - slash, point + slash, stroke.width)
                    }
                }
                x += pitch
            }
            if (after) compressed()
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Steps(progress: TodoProgress, prefill: Prefill?, waiting: @Composable (() -> Unit) -> Unit, close: () -> Unit) {
    val position = (progress.focus ?: progress.first) - progress.first
    val state = rememberLazyListState(position)
    ModalBottomSheet(onDismissRequest = close, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        LaunchedEffect(state) {
            val layout = snapshotFlow { state.layoutInfo }.first { it.visibleItemsInfo.isNotEmpty() }
            val item = layout.visibleItemsInfo.find { it.index == position } ?: return@LaunchedEffect
            val available = layout.viewportEndOffset - layout.afterContentPadding
            state.scrollToItem(position, -((available - item.size) / 2).coerceAtLeast(0))
        }
        val colors = MaterialTheme.colorScheme
        Text("${progress.done} of ${progress.total} done", Modifier.padding(horizontal = 24.dp).semantics { heading() },
            style = MaterialTheme.typography.titleLarge)
        if (prefill != null) Text("$READING_PROMPT: ${prefill.facts.joinToString(" · ")}", Modifier.padding(horizontal = 24.dp, vertical = 4.dp),
            style = MaterialTheme.typography.bodySmall)
        waiting(close)
        if (progress.items.size < progress.total) {
            val last = progress.first + progress.items.size
            val omitted = listOfNotNull(progress.first.takeIf { it > 0 }?.let { "$it earlier" },
                (progress.total - last).takeIf { it > 0 }?.let { "$it later" }).joinToString(", ")
            Text("Steps ${progress.first + 1}–$last · $omitted not shown", Modifier.padding(horizontal = 24.dp, vertical = 4.dp),
                style = MaterialTheme.typography.bodySmall)
        }
        LazyColumn(Modifier.heightIn(max = (STEP_HEIGHT * 7).dp), state, contentPadding = PaddingValues(horizontal = 24.dp, vertical = 12.dp)) {
            items(progress.items.size) { index ->
                val item = progress.items[index]
                val selected = index == position
                val status = when (item.state) {
                    TodoState.Pending -> if (selected) "Next" else "Pending"
                    TodoState.Active -> "In progress"
                    TodoState.Cancelled -> "Cancelled"
                    TodoState.Done -> "Done"
                }
                Column(Modifier.fillMaxWidth().heightIn(min = STEP_HEIGHT.dp).semantics(mergeDescendants = true) {}
                    .padding(vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text("Step ${index + progress.first + 1} of ${progress.total} · $status", style = MaterialTheme.typography.labelMedium,
                        color = if (selected) colors.primary else colors.onSurfaceVariant)
                    Text(previewText(item.text), style = MaterialTheme.typography.bodyLarge, fontWeight = if (selected) FontWeight.SemiBold else null)
                }
            }
        }
    }
}
