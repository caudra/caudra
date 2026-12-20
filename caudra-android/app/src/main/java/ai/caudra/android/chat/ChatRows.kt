package ai.caudra.android.chat

import ai.caudra.android.detectSideSwipe
import ai.caudra.android.hintTop
import ai.caudra.android.rememberSlide
import ai.caudra.android.revealOffset
import ai.caudra.android.revealed
import android.content.ClipData
import android.os.Build
import android.widget.Toast
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.focusable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.absoluteOffset
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Build
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Delete
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.Language
import androidx.compose.material.icons.rounded.MoreHoriz
import androidx.compose.material.icons.rounded.Psychology
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.AbsoluteAlignment
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.isShiftPressed
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import kotlin.math.roundToInt
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

private const val THINKING = "Thinking"
private const val WORKING = "Working…"
private const val STOPPING = "Stopping…"
private const val MAX_CODE_COLUMNS = 2048
private const val MAX_ACTION_CHARS = 128 * 1024
private const val ACTION_TOO_LARGE = "This message is too long. Select a shorter passage instead."
private const val MORE = "More"
private val REVEAL_WIDTH = 88.dp

@Composable
internal fun EntryRow(
    entry: Entry,
    read: suspend (OutputRef) -> List<OutputSection>,
    enabled: Boolean,
    cite: (String) -> Unit,
    review: (List<PassageSource>) -> Unit,
    streaming: Boolean = false,
) {
    if (entry is Compaction) {
        Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
            Text("Context compacted here", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        return
    }
    val sources = remember(entry) { entry.passageSources() }
    val label = sources.firstOrNull()?.let { if (entry is ToolCall) "Tool" else it.label }
    val user = entry is Message && entry.role == Role.User
    val copy = copyText()
    RevealRow(label, { close -> RowActions(entry, sources, enabled, cite, review, copy, close) }) {
        Box(Modifier.fillMaxWidth().heightIn(min = 48.dp), contentAlignment = if (user) Alignment.CenterEnd else Alignment.CenterStart) {
            when (entry) {
                is Message -> when (entry.role) {
                    Role.User -> UserMessage(entry.text)
                    Role.Agent -> Markdown(entry.text, streaming = streaming)
                    Role.Thought -> Thought(entry.text, streaming)
                }
                is ToolCall -> ToolRow(entry, read)
                is Compaction -> Unit
            }
        }
    }
}

@Composable
private fun RevealRow(label: String?, menu: @Composable (() -> Unit) -> Unit, content: @Composable () -> Unit) {
    val slide = rememberSlide()
    val reveal = with(LocalDensity.current) { REVEAL_WIDTH.toPx() }
    var open by remember { mutableStateOf(false) }
    var menuOpen by remember { mutableStateOf(false) }
    var top by remember { mutableIntStateOf(0) }
    val moved by remember { derivedStateOf { slide.offset < 0f } }
    fun rest(next: Boolean) {
        open = next
        slide.settle(if (next) -reveal else 0f)
    }
    fun more(): Boolean {
        if (moved) rest(false)
        menuOpen = true
        return true
    }
    val actions = if (label == null) Modifier else Modifier.semantics {
        customActions = listOf(CustomAccessibilityAction("$label actions", ::more))
    }.onKeyEvent {
        it.type == KeyEventType.KeyDown && (it.key == Key.Menu || (it.isShiftPressed && it.key == Key.F10)) && more()
    }.focusable()
    Box(Modifier.clipToBounds().then(actions)) {
        if (moved || menuOpen) Box(Modifier.align(AbsoluteAlignment.TopRight).absoluteOffset { IntOffset(0, top) }.width(REVEAL_WIDTH)) {
            if (moved) FilledTonalButton({ more() },
                Modifier.fillMaxWidth().then(if (open) Modifier else Modifier.clearAndSetSemantics {}),
                contentPadding = PaddingValues(horizontal = 4.dp)) {
                Icon(Icons.Rounded.MoreHoriz, null, Modifier.size(18.dp))
                Text(MORE, Modifier.padding(start = 4.dp), maxLines = 1)
            }
            if (menuOpen) menu { menuOpen = false }
        }
        Box(Modifier.graphicsLayer { translationX = slide.offset }.background(MaterialTheme.colorScheme.background)
            .then(if (label != null) Modifier.pointerInput(reveal) {
                detectSideSwipe({ slide.move(revealOffset(slide.offset, it, reveal)) }, { y ->
                    top = hintTop(y, size.height.toFloat(), 48.dp.toPx()).roundToInt()
                }) { lifted -> rest(if (lifted) revealed(slide.offset, reveal) else open) }
            } else Modifier)) { content() }
    }
}

@Composable
private fun RowActions(
    entry: Entry, sources: List<PassageSource>, enabled: Boolean, cite: (String) -> Unit,
    review: (List<PassageSource>) -> Unit, copy: (String, String) -> Unit, close: () -> Unit,
) {
    val context = LocalContext.current
    DropdownMenu(true, close) {
        sources.forEach { source ->
            val action = when (source.label) {
                "Tool call" -> "Copy input"
                "Tool result" -> "Copy output"
                else -> "Copy"
            }
            DropdownMenuItem({ Text(action) }, { close(); copy(action, source.text) })
        }
        if (entry is Message && entry.role == Role.Agent) {
            DropdownMenuItem({ Text("Copy as Markdown") }, {
                close()
                copy("Markdown", if (entry.text.length <= MAX_ACTION_CHARS) closeOpenBlocks(entry.text) else entry.text)
            })
        }
        if (entry is Message) DropdownMenuItem({ Text("Cite in composer") }, {
            close()
            if (entry.text.length > MAX_ACTION_CHARS) Toast.makeText(context, ACTION_TOO_LARGE, Toast.LENGTH_LONG).show()
            else cite(quoteMessage(entry.text))
        }, enabled = enabled)
        DropdownMenuItem({ Text("Review passages") }, {
            close()
            if (sources.any { it.text.length > MAX_ACTION_CHARS }) Toast.makeText(context, ACTION_TOO_LARGE, Toast.LENGTH_LONG).show()
            else review(sources)
        }, enabled = enabled)
    }
}

@Composable
internal fun Working(stopping: Boolean) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
        Text(if (stopping) STOPPING else WORKING, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun UserMessage(text: String) {
    val colors = MaterialTheme.colorScheme
    val review = remember(text) { reviewedMessage(text) }
    Surface(shape = RoundedCornerShape(22.dp, 22.dp, 6.dp, 22.dp), color = colors.primaryContainer) {
        val padding = Modifier.padding(horizontal = 16.dp, vertical = 11.dp)
        if (review == null) Markdown(text, padding) else Column(padding, verticalArrangement = Arrangement.spacedBy(10.dp)) {
            if (review.prefix.isNotEmpty()) Markdown(review.prefix)
            review.notes.forEachIndexed { index, note ->
                if (index > 0 || review.prefix.isNotEmpty()) HorizontalDivider(color = colors.primary.copy(alpha = 0.25f))
                SelectionContainer {
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(note.label, style = MaterialTheme.typography.labelMedium)
                        if (note.quote.isNotEmpty()) Text(note.quote, Modifier.quoteBar(colors.primary), style = MaterialTheme.typography.bodyMedium)
                        Text(note.comment, style = MaterialTheme.typography.bodyLarge)
                    }
                }
            }
        }
    }
}

@Composable
internal fun CodeBlock(block: Block.Code, copyLabel: String? = null) {
    val colors = MaterialTheme.colorScheme
    val wrap = remember(block.text) { block.text.lineSequence().any { it.length > MAX_CODE_COLUMNS } }
    Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(14.dp), color = colors.surfaceContainer) {
        Column(Modifier.padding(vertical = 12.dp)) {
            if (copyLabel != null) Row(
                Modifier.padding(horizontal = 14.dp), verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(block.language, Modifier.weight(1f), style = MaterialTheme.typography.labelSmall, color = colors.onSurfaceVariant)
                DisableSelection { CopyCode(copyLabel, block.text) }
            }
            val scroll = if (wrap) Modifier else Modifier.horizontalScroll(rememberScrollState())
            Text(
                block.text,
                scroll.padding(horizontal = 14.dp, vertical = 4.dp),
                style = MaterialTheme.typography.bodySmall,
                fontFamily = FontFamily.Monospace,
                softWrap = wrap,
            )
        }
    }
}

@Composable
private fun CopyCode(label: String, text: String) {
    val copy = copyText()
    TextButton({ copy(label, text) }, enabled = text.isNotEmpty()) { Text(label) }
}

@Composable
private fun copyText(): (String, String) -> Unit {
    val clipboard = LocalClipboard.current
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    return { label, text ->
        if (text.length > MAX_ACTION_CHARS) Toast.makeText(context, ACTION_TOO_LARGE, Toast.LENGTH_LONG).show()
        else scope.launch {
            try {
                clipboard.setClipEntry(ClipEntry(ClipData.newPlainText(label, text)))
                if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) Toast.makeText(context, "Copied", Toast.LENGTH_SHORT).show()
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                Toast.makeText(context, "Couldn’t copy this text.", Toast.LENGTH_SHORT).show()
            }
        }
    }
}

@Composable
private fun Thought(text: String, streaming: Boolean) {
    val colors = MaterialTheme.colorScheme
    var open by rememberSaveable { mutableStateOf(false) }
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(
            Modifier.clip(RoundedCornerShape(12.dp)).clickable { open = !open }.heightIn(min = 48.dp).padding(horizontal = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(Icons.Rounded.Psychology, null, Modifier.size(18.dp), tint = colors.onSurfaceVariant)
            Text(THINKING, style = MaterialTheme.typography.labelLarge, color = colors.onSurfaceVariant)
            Icon(if (open) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore, null, Modifier.size(18.dp), tint = colors.onSurfaceVariant)
        }
        if (open) Markdown(text, Modifier.padding(start = 26.dp), streaming = streaming)
    }
}

private fun kindIcon(kind: String): ImageVector = when (kind) {
    "read" -> Icons.Rounded.Description
    "edit" -> Icons.Rounded.Edit
    "delete" -> Icons.Rounded.Delete
    "search" -> Icons.Rounded.Search
    "execute" -> Icons.Rounded.Terminal
    "think" -> Icons.Rounded.Psychology
    "fetch" -> Icons.Rounded.Language
    else -> Icons.Rounded.Build
}

@Composable
private fun ToolRow(call: ToolCall, read: suspend (OutputRef) -> List<OutputSection>) {
    var open by rememberSaveable(call.key) { mutableStateOf(false) }
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        val toggle = if (call.output == null) Modifier else Modifier.clickable { open = !open }
        ToolHeader(call, toggle, open)
        if (open && call.deferred != null) {
            OutputReader(call.title, call.deferred, read)
        } else if (open && call.output != null) {
            SelectionContainer { CodeBlock(Block.Code("", call.output)) }
        }
    }
}

@Composable
private fun ToolHeader(call: ToolCall, modifier: Modifier, open: Boolean) {
    val colors = MaterialTheme.colorScheme
    Row(modifier.heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Box(Modifier.size(30.dp).clip(CircleShape).background(colors.surfaceContainerHigh), contentAlignment = Alignment.Center) {
            Icon(kindIcon(call.kind), null, Modifier.size(16.dp), tint = colors.onSurfaceVariant)
        }
        Text(
            call.title,
            Modifier.weight(1f),
            style = MaterialTheme.typography.bodyMedium,
            color = colors.onSurfaceVariant,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        when (call.status) {
            ToolStatus.Pending, ToolStatus.Running -> CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
            ToolStatus.Done -> Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = colors.primary)
            ToolStatus.Failed -> Icon(Icons.Rounded.ErrorOutline, null, Modifier.size(18.dp), tint = colors.error)
        }
        if (call.output != null) {
            Icon(if (open) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore, null, Modifier.size(18.dp), tint = colors.onSurfaceVariant)
        }
    }
}
