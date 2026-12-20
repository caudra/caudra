package ai.caudra.android.chat

import ai.caudra.android.detectSideSwipe
import ai.caudra.android.rememberSlide
import ai.caudra.android.revealOffset
import ai.caudra.android.revealed
import android.content.ClipData
import android.os.Build
import android.widget.Toast
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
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
import androidx.compose.foundation.verticalScroll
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
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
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
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

private const val THINKING = "Thinking"
private const val WORKING = "Working…"
private const val STOPPING = "Stopping…"
private const val COPY_CODE = "Copy code"
private const val COPY_SHOWN_CODE = "Copy shown code"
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
) {
    if (entry is Compaction) {
        Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
            Text("Context compacted here", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        return
    }
    val user = entry is Message && entry.role == Role.User
    val sources = remember(entry) { entry.passageSources() }
    var menu by remember { mutableStateOf(false) }
    RevealRow(sources.isNotEmpty(), { menu = true }) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = if (user) Arrangement.End else Arrangement.Start) {
            if (user) RowActions(entry, sources, enabled, cite, review, menu) { menu = it }
            Box(Modifier.weight(1f, fill = !user).heightIn(min = 48.dp), contentAlignment = Alignment.CenterStart) {
                when (entry) {
                    is Message -> when (entry.role) {
                        Role.User -> UserMessage(entry.text)
                        Role.Agent -> Markdown(entry.text)
                        Role.Thought -> Thought(entry.text)
                    }
                    is ToolCall -> ToolRow(entry, read)
                    is Compaction -> Unit
                }
            }
            if (!user) RowActions(entry, sources, enabled, cite, review, menu) { menu = it }
        }
    }
}

@Composable
private fun RevealRow(active: Boolean, more: () -> Unit, content: @Composable () -> Unit) {
    val slide = rememberSlide()
    val reveal = with(LocalDensity.current) { REVEAL_WIDTH.toPx() }
    var open by remember { mutableStateOf(false) }
    val moved by remember { derivedStateOf { slide.offset < 0f } }
    fun rest(next: Boolean) {
        open = next
        slide.settle(if (next) -reveal else 0f)
    }
    Box(Modifier.clipToBounds()) {
        if (moved) FilledTonalButton({ rest(false); more() },
            Modifier.align(Alignment.CenterEnd).width(REVEAL_WIDTH).padding(start = 8.dp).then(if (open) Modifier else Modifier.clearAndSetSemantics {}),
            contentPadding = PaddingValues(horizontal = 8.dp)) {
            Icon(Icons.Rounded.MoreHoriz, null, Modifier.size(18.dp))
            Text(MORE, Modifier.padding(start = 4.dp), maxLines = 1)
        }
        Box(Modifier.graphicsLayer { translationX = slide.offset }.background(MaterialTheme.colorScheme.background)
            .then(if (active) Modifier.pointerInput(reveal) {
                detectSideSwipe({ slide.move(revealOffset(slide.offset, it, reveal)) }) { lifted -> rest(if (lifted) revealed(slide.offset, reveal) else open) }
            } else Modifier)) { content() }
    }
}

@Composable
private fun RowActions(entry: Entry, sources: List<PassageSource>, enabled: Boolean, cite: (String) -> Unit, review: (List<PassageSource>) -> Unit,
    open: Boolean, show: (Boolean) -> Unit) {
    if (sources.isEmpty()) return
    val copy = copyText()
    val context = LocalContext.current
    val label = if (entry is ToolCall) "Tool" else sources.first().label
    Box {
        IconButton({ show(true) }) {
            Icon(Icons.Rounded.MoreHoriz, "$label actions", Modifier.size(20.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        if (open) DropdownMenu(true, { show(false) }) {
            sources.forEach { source ->
                val action = when (source.label) {
                    "Tool call" -> "Copy input"
                    "Tool result" -> "Copy output"
                    else -> "Copy"
                }
                DropdownMenuItem({ Text(action) }, { show(false); copy(action, source.text) })
            }
            if (entry is Message && entry.role == Role.Agent) {
                DropdownMenuItem({ Text("Copy as Markdown") }, {
                    show(false)
                    copy("Markdown", if (entry.text.length <= MAX_ACTION_CHARS) closeOpenBlocks(entry.text) else entry.text)
                })
            }
            if (entry is Message) DropdownMenuItem({ Text("Cite in composer") }, {
                show(false)
                if (entry.text.length > MAX_ACTION_CHARS) Toast.makeText(context, ACTION_TOO_LARGE, Toast.LENGTH_LONG).show()
                else cite(quoteMessage(entry.text))
            }, enabled = enabled)
            DropdownMenuItem({ Text("Review passages") }, {
                show(false)
                if (sources.any { it.text.length > MAX_ACTION_CHARS }) Toast.makeText(context, ACTION_TOO_LARGE, Toast.LENGTH_LONG).show()
                else review(sources)
            }, enabled = enabled)
        }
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
internal fun Markdown(text: String, modifier: Modifier = Modifier, privateChat: Boolean = false) {
    var pages by rememberSaveable { mutableIntStateOf(1) }
    val shown = remember(text, pages) { markdownPage(text, pages) }
    val parts = remember(shown) { blocks(shown) }
    val more = shown.length < text.length
    val colors = MaterialTheme.colorScheme
    val type = MaterialTheme.typography
    SelectionContainer(modifier) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            parts.forEach { block ->
                when (block) {
                    is Block.Prose -> Text(prose(block.text, privateChat), style = type.bodyLarge)
                    is Block.Heading -> Text(
                        prose(block.text, privateChat), Modifier.semantics { heading() },
                        style = when (block.level) {
                            1 -> type.headlineSmall
                            2 -> type.titleLarge
                            else -> type.titleMedium
                        },
                        fontWeight = FontWeight.SemiBold,
                    )
                    is Block.Item -> Row(
                        Modifier.padding(start = (block.indent.coerceAtMost(12) * 6).dp),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(if (block.marker.length == 1) "•" else block.marker, style = type.bodyLarge)
                        Text(prose(block.text, privateChat), style = type.bodyLarge)
                    }
                    is Block.Quote -> Text(
                        prose(block.text, privateChat),
                        Modifier.drawBehind {
                            drawLine(colors.outlineVariant, Offset.Zero, Offset(0f, size.height), 4.dp.toPx())
                        }.padding(start = 12.dp),
                        style = type.bodyLarge,
                        color = colors.onSurfaceVariant,
                    )
                    Block.Rule -> HorizontalDivider()
                    is Block.Code -> CodeBlock(block, if (more && block === parts.last()) COPY_SHOWN_CODE else COPY_CODE)
                }
            }
            if (more) DisableSelection { TextButton({ pages++ }) { Text("Show more") } }
        }
    }
}

@Composable
private fun prose(text: String, privateChat: Boolean): AnnotatedString {
    val code = MaterialTheme.colorScheme.surfaceContainerHigh
    val link = MaterialTheme.colorScheme.primary
    val image = LocalChatImage.current
    var review by remember { mutableStateOf<String?>(null) }
    review?.let { ReviewLink(it) { review = null } }
    return remember(text, code, link, privateChat, image) {
        buildAnnotatedString {
            spans(text).forEach { span ->
                when (span.style) {
                    Style.Plain -> append(span.text)
                    Style.Bold -> withStyle(SpanStyle(fontWeight = FontWeight.SemiBold)) { append(span.text) }
                    Style.Italic -> withStyle(SpanStyle(fontStyle = FontStyle.Italic)) { append(span.text) }
                    Style.Strike -> withStyle(SpanStyle(textDecoration = TextDecoration.LineThrough)) { append(span.text) }
                    Style.Code -> withStyle(SpanStyle(fontFamily = FontFamily.Monospace, background = code)) { append(span.text) }
                    Style.Link, Style.Image -> if (privateChat || span.style == Style.Image && image == null) append(span.text) else {
                        val styles = TextLinkStyles(SpanStyle(color = link, textDecoration = TextDecoration.Underline))
                        withLink(LinkAnnotation.Clickable("review", styles) {
                            if (span.style == Style.Image) image?.invoke(requireNotNull(span.url)) else review = span.url
                        }) { append(span.text) }
                    }
                }
            }
        }
    }
}

@Composable
private fun ReviewLink(url: String, dismiss: () -> Unit) {
    val handler = LocalUriHandler.current
    var failed by remember(url) { mutableStateOf(false) }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text("Open link in another app?") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                SelectionContainer { Text(url, fontFamily = FontFamily.Monospace) }
                if (failed) Text("Could not open this link.", color = MaterialTheme.colorScheme.error)
            }
        },
        confirmButton = {
            TextButton({
                try {
                    handler.openUri(url)
                    dismiss()
                } catch (_: IllegalArgumentException) {
                    failed = true
                } catch (_: SecurityException) {
                    failed = true
                }
            }) { Text("Open") }
        },
        dismissButton = { TextButton(dismiss) { Text("Cancel") } },
    )
}

@Composable
private fun CodeBlock(block: Block.Code, copyLabel: String? = null) {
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
private fun Thought(text: String) {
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
        if (open) Markdown(text, Modifier.padding(start = 26.dp))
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
