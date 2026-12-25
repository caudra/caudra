package ai.caudra.android.chat

import ai.caudra.android.ActionLabel
import ai.caudra.android.detectSideSwipe
import ai.caudra.android.hintTop
import ai.caudra.android.rememberSlide
import ai.caudra.android.revealOffset
import ai.caudra.android.revealed
import android.content.ClipData
import android.content.Context
import android.os.Build
import android.text.format.DateUtils
import android.widget.Toast
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.focusable
import androidx.compose.foundation.gestures.detectTapGestures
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
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Code
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.automirrored.rounded.FactCheck
import androidx.compose.material.icons.rounded.FormatQuote
import androidx.compose.material.icons.rounded.Info
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.MoreHoriz
import androidx.compose.material.icons.rounded.Psychology
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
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
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.graphics.luminance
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
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role as SemanticsRole
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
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
private const val EXECUTION_DETAILS = "Execution details"
private val REVEAL_WIDTH = 88.dp

@Composable
internal fun EntryRow(
    entry: Entry,
    read: suspend (OutputRef) -> List<OutputSection>,
    enabled: Boolean,
    cite: (String) -> Unit,
    review: (List<PassageSource>) -> Unit,
    streaming: Boolean = false,
    start: StreamStart? = null,
    inPager: Boolean = false,
    find: FindHighlight? = null,
    changes: RowChanges? = null,
) {
    if (entry is Compaction) {
        Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
            Text(if (entry.complete) "Context compacted here" else "Compacting context…", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        return
    }
    if (entry is Notices) {
        CompositionLocalProvider(LocalFindHighlight provides find) { NoticeRow(entry, Modifier.findRow(find)) }
        return
    }
    val sources = remember(entry) { entry.passageSources() }
    val label = if (entry is ToolCall) "Tool" else sources.firstOrNull()?.label
    var inspecting by remember(entry.key) { mutableStateOf(false) }
    val details: (() -> Unit)? = if (entry is ToolCall) ({ inspecting = true }) else null
    if (inspecting && entry is ToolCall) ExecutionDetails(entry) { inspecting = false }
    val user = entry is Message && entry.role == Role.User
    val copy = copyText()
    val streamed = remember(entry.key) { booleanArrayOf(false) }
    if (streaming && entry is Message) streamed[0] = true
    RevealRow(label, details, inPager, { close -> RowActions(entry, sources, enabled, cite, review, copy, details, close, inPager, changes) }) {
        Box((if (streamed[0]) Modifier.growsInPlace() else Modifier).fillMaxWidth().heightIn(min = 48.dp).findRow(find), contentAlignment = if (user) Alignment.CenterEnd else Alignment.CenterStart) {
            CompositionLocalProvider(LocalFindHighlight provides find) {
                when (entry) {
                    is Message -> when (entry.role) {
                        Role.User -> UserMessage(entry.sent?.text ?: entry.text, entry.sent)
                        Role.Agent -> Markdown(entry.text, streaming = streaming, start = start)
                        Role.Thought -> Thought(entry.text, streaming)
                    }
                    is ToolCall -> ToolCard(entry, read)
                    is Compaction, is Notices -> Unit
                }
            }
        }
    }
}

@Composable
private fun RevealRow(label: String?, details: (() -> Unit)?, inPager: Boolean, menu: @Composable (() -> Unit) -> Unit, content: @Composable () -> Unit) {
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
        customActions = buildList {
            add(CustomAccessibilityAction("$label actions", ::more))
            if (details != null) add(CustomAccessibilityAction(EXECUTION_DETAILS) { details(); true })
        }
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
            .then(if (label != null) Modifier.pointerInput(reveal, inPager) {
                if (inPager) return@pointerInput detectTapGestures(onLongPress = { more() })
                detectSideSwipe({ slide.move(revealOffset(slide.offset, it, reveal)) }, { y ->
                    top = hintTop(y, size.height.toFloat(), 48.dp.toPx()).roundToInt()
                }) { lifted -> rest(if (lifted) revealed(slide.offset, reveal) else open) }
            } else Modifier)) { content() }
    }
}

@Composable
private fun RowActions(
    entry: Entry, sources: List<PassageSource>, enabled: Boolean, cite: (String) -> Unit,
    review: (List<PassageSource>) -> Unit, copy: (String, String) -> Unit, details: (() -> Unit)?, close: () -> Unit, inPager: Boolean, changes: RowChanges?,
) {
    val context = LocalContext.current
    val copyOnly = inPager || LocalPrivateChat.current
    DropdownMenu(true, close) {
        if (entry is Message) entryId(entry.key)?.let(MessageIds::createdAt)?.let { at ->
            Text("${if (entry.role == Role.User) "Sent" else "Created"} ${moment(context, at)}", Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        if (details != null) DropdownMenuItem({ Text(EXECUTION_DETAILS) }, { close(); details() }, leadingIcon = { Icon(Icons.Rounded.Info, null) })
        sources.forEach { source ->
            val action = when (source.label) {
                "Tool call" -> "Copy input"
                "Tool result" -> "Copy output"
                else -> "Copy"
            }
            DropdownMenuItem({ Text(action) }, { close(); copy(action, source.text) }, leadingIcon = { Icon(Icons.Rounded.ContentCopy, null) })
        }
        if (entry is Message && entry.role == Role.Agent) {
            DropdownMenuItem({ Text("Copy as Markdown") }, {
                close()
                copy("Markdown", if (entry.text.length <= MAX_ACTION_CHARS) closeOpenBlocks(entry.text) else entry.text)
            }, leadingIcon = { Icon(Icons.Rounded.Code, null) })
        }
        if (copyOnly) return@DropdownMenu
        if (entry is Message) DropdownMenuItem({ Text("Cite in composer") }, {
            close()
            if (entry.text.length > MAX_ACTION_CHARS) Toast.makeText(context, ACTION_TOO_LARGE, Toast.LENGTH_LONG).show()
            else cite(quoteMessage(entry.text))
        }, leadingIcon = { Icon(Icons.Rounded.FormatQuote, null) }, enabled = enabled)
        if (sources.isNotEmpty()) DropdownMenuItem({ Text("Review passages") }, {
            close()
            if (sources.any { it.text.length > MAX_ACTION_CHARS }) Toast.makeText(context, ACTION_TOO_LARGE, Toast.LENGTH_LONG).show()
            else review(sources)
        }, leadingIcon = { Icon(Icons.AutoMirrored.Rounded.FactCheck, null) }, enabled = enabled)
        val offered = changes?.offered(entry).orEmpty()
        if (offered.isNotEmpty()) HorizontalDivider(Modifier.padding(vertical = 4.dp))
        offered.forEach { change ->
            DropdownMenuItem({ Text(change.label) }, { close(); changes?.choose(entry, change) }, leadingIcon = { Icon(change.icon, null) })
        }
    }
}

private fun moment(context: Context, at: Long): String {
    val date = if (DateUtils.isToday(at)) 0 else DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_ABBREV_MONTH
    return DateUtils.formatDateTime(context, at, DateUtils.FORMAT_SHOW_TIME or date)
}

@Composable
private fun ExecutionDetails(call: ToolCall, close: () -> Unit) {
    val sections = remember(call) { call.executionDetails() }
    AlertDialog(
        onDismissRequest = close,
        title = { Text(EXECUTION_DETAILS) },
        text = {
            LazyColumn(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                items(sections.size) { index ->
                    val section = sections[index]
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        if (index > 0) HorizontalDivider()
                        Text(section.title, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleSmall)
                        section.fields.forEach { field ->
                            Column(Modifier.fillMaxWidth().semantics(mergeDescendants = true) {}) {
                                Text(field.label, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                Text(field.value, style = MaterialTheme.typography.bodyMedium)
                            }
                        }
                    }
                }
            }
        },
        confirmButton = { TextButton(close) { Text("Close") } },
    )
}

@Composable
internal fun Working(stopping: Boolean, prefill: Prefill? = null, wait: RequestWait? = null, actions: WaitActions? = null) {
    val reading = lastingPrefill(prefill)
    val waiting = waitWords(wait)
    if (reading != null && !stopping) PrefillRow(reading)
    else if (waiting != null && !stopping) WaitRow(waiting, wait?.model, actions)
    else Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
        Text(if (stopping) STOPPING else WORKING, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

/** Where the request stands, whose model and [actions] show behind a tap. A screen reader hears it change, not each second. */
@Composable
private fun WaitRow(words: WaitWords, model: String?, actions: WaitActions?) {
    val colors = MaterialTheme.colorScheme
    var open by remember { mutableStateOf(false) }
    Row(
        Modifier.fillMaxWidth().clickable(enabled = model != null || actions != null, role = SemanticsRole.Button, onClickLabel = "Show details") { open = true }
            .clearAndSetSemantics {
                contentDescription = words.stands
                liveRegion = LiveRegionMode.Polite
            },
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
        Text(words.stands, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.bodyMedium, color = colors.onSurfaceVariant)
        Text(words.time, style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant, maxLines = 1)
    }
    DropdownMenu(open, { open = false }) { WaitDetails(words, model, actions) { open = false } }
}

@Composable
private fun UserMessage(text: String, sent: SentContent?) {
    val colors = MaterialTheme.colorScheme
    val review = remember(text) { reviewedMessage(text) }
    Surface(shape = RoundedCornerShape(22.dp, 22.dp, 6.dp, 22.dp), color = colors.primaryContainer) {
        Column(Modifier.padding(horizontal = 16.dp, vertical = 11.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            if (review == null && text.isNotBlank()) Markdown(text)
            if (review != null) {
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
            if (sent != null) SentFiles(sent.files, sent.more)
        }
    }
}

@Composable
internal fun CodeBlock(block: Block.Code, copyLabel: String? = null) {
    val colors = MaterialTheme.colorScheme
    val wrap = remember(block.text) { block.text.lineSequence().any { it.length > MAX_CODE_COLUMNS } }
    Surface(Modifier.blockReveal().fillMaxWidth(), shape = RoundedCornerShape(14.dp), color = colors.surfaceContainer) {
        Column(Modifier.padding(vertical = 12.dp)) {
            if (copyLabel != null) Row(
                Modifier.padding(horizontal = 14.dp), verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(block.language, Modifier.weight(1f), style = MaterialTheme.typography.labelSmall, color = colors.onSurfaceVariant)
                DisableSelection { CopyCode(copyLabel, block.text) }
            }
            val scroll = if (wrap) Modifier else Modifier.horizontalScroll(rememberScrollState())
            val text = if (shellLanguage(block.language)) shellText(block.text) else AnnotatedString(block.text)
            val found = highlighted(text)
            Text(
                found?.text ?: text,
                scroll.padding(horizontal = 14.dp, vertical = 4.dp).then(found?.modifier ?: Modifier),
                style = MaterialTheme.typography.bodySmall,
                fontFamily = FontFamily.Monospace,
                softWrap = wrap,
                onTextLayout = found?.measure ?: {},
            )
        }
    }
}

@Composable
internal fun CopyCode(label: String, text: String) {
    val copy = copyText()
    TextButton({ copy(label, text) }, enabled = text.isNotEmpty()) { ActionLabel(Icons.Rounded.ContentCopy, label) }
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
internal fun Thought(text: String, streaming: Boolean) {
    var open by rememberSaveable { mutableStateOf(true) }
    val ground = MaterialTheme.colorScheme.background
    QuietTheme { StickyCard(open, ground, Modifier.fillMaxWidth(), title = { fold ->
        val ink = LocalContentColor.current
        Box(Modifier.fillMaxWidth()) { Row(
            Modifier.clip(RoundedCornerShape(12.dp)).semantics { stateDescription = if (open) "Expanded" else "Collapsed" }
                .clickable {
                    if (open) fold()
                    open = !open
                }.heightIn(min = 48.dp).padding(horizontal = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(Icons.Rounded.Psychology, null, Modifier.size(16.dp), tint = ink)
            Text(THINKING, style = MaterialTheme.typography.labelMedium)
            Icon(if (open) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore, null, Modifier.size(16.dp), tint = ink)
        } }
    }) { Markdown(text, Modifier.padding(start = 26.dp), streaming = streaming) } }
}

/** Small type in one dim ink, as dim as small text stays readable. */
@Composable
private fun QuietTheme(content: @Composable () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val type = MaterialTheme.typography
    val quiet = remember(colors) {
        val ink = lerp(colors.onSurfaceVariant, colors.background, if (colors.background.luminance() < 0.5f) 0.35f else 0.15f)
        colors.copy(onSurface = ink, onSurfaceVariant = ink)
    }
    val small = remember(type) {
        type.copy(headlineSmall = type.bodySmall, titleLarge = type.bodySmall, titleMedium = type.bodySmall,
            bodyLarge = type.bodySmall, bodyMedium = type.bodySmall, bodySmall = type.labelSmall)
    }
    MaterialTheme(quiet, typography = small) {
        CompositionLocalProvider(LocalContentColor provides quiet.onSurface, content = content)
    }
}
