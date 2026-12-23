package ai.caudra.android.chat

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckBox
import androidx.compose.material.icons.rounded.CheckBoxOutlineBlank
import androidx.compose.material.icons.rounded.DisabledByDefault
import androidx.compose.material.icons.rounded.IndeterminateCheckBox
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.BaselineShift
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em

private const val COPY_CODE = "Copy code"
private const val COPY_SHOWN_CODE = "Copy shown code"
private const val SHOW_MORE = "Show more"
private const val LINK_TAG = "review"
private const val BULLETS = "•◦▪"
private const val CANCELLED_ALPHA = 0.6f
private const val STRIPE_ALPHA = 0.4f
private const val NOTE_SCALE = 0.75f
private val BLOCK_GAP = 8.dp
private val ITEM_GAP = 4.dp
private val QUOTE_BAR = 4.dp
private val QUOTE_INDENT = 12.dp
private val MARKER_WIDTH = 16.dp
private val TASK_ICON = 20.dp
private val CELL_PADDING_X = 12.dp
private val CELL_PADDING_Y = 6.dp
private val MIN_CELL_WIDTH = 48.dp
private val MAX_CELL_WIDTH = 280.dp

internal val LocalPrivateChat = staticCompositionLocalOf { false }

private class Ink(
    val privateChat: Boolean,
    private val image: ((String) -> Unit)?,
    private val review: MutableState<Target?>,
    private val code: Color,
    private val note: Color,
    private val link: TextLinkStyles,
) {
    fun text(spans: List<Span>): AnnotatedString = buildAnnotatedString {
        for (span in spans) {
            val style = span.marks.style(code, note)
            val target = span.target?.takeUnless { privateChat || it is Target.Picture && image == null }
            if (target == null) styled(style, span.text)
            else withLink(LinkAnnotation.Clickable(LINK_TAG, link) { follow(target) }) { styled(style, span.text) }
        }
    }

    private fun follow(target: Target) {
        if (target is Target.Picture) {
            review.value = null
            image?.invoke(target.source)
        } else review.value = target
    }
}

private fun AnnotatedString.Builder.styled(style: SpanStyle?, text: String) {
    if (style == null) append(text) else withStyle(style) { append(text) }
}

private fun Marks.style(background: Color, note: Color): SpanStyle? {
    if (this == Marks.None) return null
    val raised = Marks.Note in this
    val code = Marks.Code in this
    return SpanStyle(
        color = if (raised) note else Color.Unspecified,
        fontSize = if (raised) NOTE_SCALE.em else TextUnit.Unspecified,
        fontWeight = if (Marks.Bold in this) FontWeight.SemiBold else null,
        fontStyle = if (Marks.Italic in this) FontStyle.Italic else null,
        fontFamily = if (code) FontFamily.Monospace else null,
        baselineShift = if (raised) BaselineShift.Superscript else null,
        background = if (code) background else Color.Unspecified,
        textDecoration = if (Marks.Strike in this) TextDecoration.LineThrough else null,
    )
}

@Composable
internal fun previewText(source: String) = previewText(remember(source) { previewSpans(source) })

@Composable
internal fun previewText(spans: List<Span>): AnnotatedString {
    val colors = MaterialTheme.colorScheme
    return remember(spans, colors.surfaceContainerHigh, colors.primary) {
        buildAnnotatedString {
            for (span in spans) styled(span.marks.style(colors.surfaceContainerHigh, colors.primary), span.text)
        }
    }
}

@Composable
internal fun Markdown(text: String, modifier: Modifier = Modifier, privateChat: Boolean = LocalPrivateChat.current, streaming: Boolean = false, start: StreamStart? = null) {
    var pages by rememberSaveable { mutableIntStateOf(1) }
    val needle = LocalFindHighlight.current?.needle
    val showing = if (needle == null) pages else remember(text, pages, needle) { pagesShowing(text, pages, needle) }
    if (showing != pages) SideEffect { pages = showing }
    val shown = remember(text, showing) { markdownPage(text, showing) }
    val splitter = remember { MarkdownChunks() }
    val chunks = remember(shown) { splitter.split(shown) }
    val more = shown.length < text.length
    val reveal = rememberReveal(shown, showing, streaming, start)
    val review = remember { mutableStateOf<Target?>(null) }
    (review.value as? Target.Web)?.let { ReviewLink(it.url) { review.value = null } }
    val colors = MaterialTheme.colorScheme
    val image = LocalChatImage.current
    val ink = remember(privateChat, image, colors.surfaceContainerHigh, colors.primary) {
        Ink(privateChat, image, review, colors.surfaceContainerHigh, colors.primary,
            TextLinkStyles(SpanStyle(color = colors.primary, textDecoration = TextDecoration.Underline)))
    }
    SelectionContainer(modifier) {
        Column(verticalArrangement = Arrangement.spacedBy(BLOCK_GAP)) {
            chunks.forEachIndexed { index, chunk ->
                val last = index == chunks.lastIndex
                val live = streaming && last
                key(index) {
                    val blocks = remember(chunk, live) { parseMarkdown(if (live) streamingText(chunk) else chunk) }
                    blocks.forEachIndexed { at, block ->
                        if (block is Block.Note) {
                            if (blocks.getOrNull(at - 1) !is Block.Note) HorizontalDivider()
                            if ((review.value as? Target.Note)?.number == block.number) {
                                Footnote(block, ink) { review.value = null }
                            }
                        }
                        CompositionLocalProvider(LocalReveal provides reveal, LocalDiagramStream provides live) {
                            MarkdownBlock(block, ink, 0, if (more && last && at == blocks.lastIndex) COPY_SHOWN_CODE else COPY_CODE)
                        }
                    }
                }
            }
            if (more) DisableSelection { TextButton({ pages++ }) { Text(SHOW_MORE) } }
        }
    }
}

@Composable
private fun MarkdownBlock(block: Block, ink: Ink, depth: Int, copyLabel: String = COPY_CODE) {
    val type = MaterialTheme.typography
    when (block) {
        is Block.Paragraph -> RichText(block.spans, ink, type.bodyLarge)
        is Block.Heading -> RichText(
            block.spans, ink,
            when (block.level) {
                1 -> type.headlineSmall
                2 -> type.titleLarge
                else -> type.titleMedium
            }.copy(fontWeight = FontWeight.SemiBold),
            Modifier.semantics { heading() },
        )
        is Block.Code -> if (block.language == "mermaid" && !ink.privateChat && copyLabel == COPY_CODE) {
            Mermaid(block, LocalDiagramStream.current && block.openDiagram)
        } else CodeBlock(block, copyLabel)
        is Block.Quote -> Quote(block, ink, depth)
        is Block.Items -> Items(block, ink, depth)
        is Block.Table -> MarkdownTable(block, ink)
        Block.Rule -> HorizontalDivider()
        is Block.Note -> Row(horizontalArrangement = Arrangement.spacedBy(BLOCK_GAP)) {
            Text("${block.number}.", style = type.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(ITEM_GAP)) { Blocks(block.blocks, ink, depth) }
        }
    }
}

@Composable
private fun Blocks(blocks: List<Block>, ink: Ink, depth: Int) {
    blocks.forEach { MarkdownBlock(it, ink, depth) }
}

@Composable
private fun RichText(spans: List<Span>, ink: Ink, style: TextStyle, modifier: Modifier = Modifier, align: TextAlign = TextAlign.Unspecified) {
    val text = remember(spans, ink) { ink.text(spans) }
    val reveal = LocalReveal.current
    val words = if (reveal == Reveal.Off) null else {
        val scope = rememberCoroutineScope()
        remember { WordReveals(scope) }.also { SideEffect { it.update(text.text, reveal == Reveal.Append) } }
    }
    val found = highlighted(text)
    Text(
        found?.text ?: text,
        modifier.then(words?.draw ?: Modifier).then(found?.modifier ?: Modifier),
        style = style,
        textAlign = align,
        onTextLayout = when {
            found == null -> words?.measure ?: {}
            words == null -> found.measure
            else -> { layout ->
                words.measure(layout)
                found.measure(layout)
            }
        },
    )
}

@Composable
private fun Quote(block: Block.Quote, ink: Ink, depth: Int) {
    val colors = MaterialTheme.colorScheme
    Column(
        Modifier.drawBehind { drawLine(colors.outlineVariant, Offset.Zero, Offset(0f, size.height), QUOTE_BAR.toPx()) }.padding(start = QUOTE_INDENT),
        verticalArrangement = Arrangement.spacedBy(BLOCK_GAP),
    ) {
        CompositionLocalProvider(LocalContentColor provides colors.onSurfaceVariant) { Blocks(block.blocks, ink, depth) }
    }
}

@Composable
private fun Items(block: Block.Items, ink: Ink, depth: Int) {
    val colors = MaterialTheme.colorScheme
    Column(verticalArrangement = Arrangement.spacedBy(ITEM_GAP)) {
        block.items.forEachIndexed { index, item ->
            Row(horizontalArrangement = Arrangement.spacedBy(BLOCK_GAP)) {
                val task = item.task
                if (task == null) Text(
                    if (block.ordered) "${block.start + index}." else BULLETS[depth % BULLETS.length].toString(),
                    Modifier.widthIn(min = MARKER_WIDTH),
                    style = MaterialTheme.typography.bodyLarge,
                    color = colors.onSurfaceVariant,
                ) else Icon(
                    when (task) {
                        Task.Open -> Icons.Rounded.CheckBoxOutlineBlank
                        Task.Done -> Icons.Rounded.CheckBox
                        Task.Doing -> Icons.Rounded.IndeterminateCheckBox
                        Task.Cancelled -> Icons.Rounded.DisabledByDefault
                    },
                    taskLabel(task),
                    Modifier.padding(top = 2.dp).size(TASK_ICON),
                    tint = if (task == Task.Done) colors.primary else colors.onSurfaceVariant,
                )
                Column(
                    Modifier.weight(1f).then(if (task == Task.Cancelled) Modifier.alpha(CANCELLED_ALPHA) else Modifier),
                    verticalArrangement = Arrangement.spacedBy(ITEM_GAP),
                ) { Blocks(item.blocks, ink, depth + 1) }
            }
        }
    }
}

internal fun taskLabel(task: Task) = when (task) {
    Task.Open -> "To do"
    Task.Done -> "Done"
    Task.Doing -> "In progress"
    Task.Cancelled -> "Cancelled"
}

@Composable
private fun MarkdownTable(table: Block.Table, ink: Ink) {
    val columns = table.header.size
    if (columns == 0) return
    val colors = MaterialTheme.colorScheme
    val style = MaterialTheme.typography.bodyMedium
    val stripe = colors.surfaceContainer.copy(alpha = STRIPE_ALPHA)
    @Composable
    fun Cell(spans: List<Span>, column: Int, fill: Color, header: Boolean) = RichText(
        spans, ink, if (header) style.copy(fontWeight = FontWeight.SemiBold) else style,
        Modifier.background(fill).border(Dp.Hairline, colors.outlineVariant).padding(horizontal = CELL_PADDING_X, vertical = CELL_PADDING_Y),
        when (table.alignments.getOrNull(column)) {
            Align.Center -> TextAlign.Center
            Align.End -> TextAlign.End
            else -> TextAlign.Start
        },
    )
    Layout(
        content = {
            CompositionLocalProvider(LocalReveal provides Reveal.Off) {
                table.header.forEachIndexed { column, spans -> Cell(spans, column, colors.surfaceContainerHigh, true) }
                table.rows.forEachIndexed { row, cells ->
                    cells.forEachIndexed { column, spans -> Cell(spans, column, if (row % 2 == 1) stripe else Color.Transparent, false) }
                }
            }
        },
        modifier = Modifier.blockReveal().horizontalScroll(rememberScrollState()),
    ) { cells, _ ->
        val rows = cells.size / columns
        val minWidth = MIN_CELL_WIDTH.roundToPx()
        val maxWidth = MAX_CELL_WIDTH.roundToPx()
        val widths = IntArray(columns)
        val heights = IntArray(rows)
        for (index in cells.indices) {
            val column = index % columns
            widths[column] = maxOf(widths[column], cells[index].maxIntrinsicWidth(Constraints.Infinity).coerceIn(minWidth, maxWidth))
        }
        for (index in cells.indices) {
            val row = index / columns
            heights[row] = maxOf(heights[row], cells[index].minIntrinsicHeight(widths[index % columns]))
        }
        val placed = cells.mapIndexed { index, cell -> cell.measure(Constraints.fixed(widths[index % columns], heights[index / columns])) }
        layout(widths.sum(), heights.sum()) {
            var y = 0
            for (row in 0 until rows) {
                var x = 0
                for (column in 0 until columns) {
                    placed[row * columns + column].place(x, y)
                    x += widths[column]
                }
                y += heights[row]
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Footnote(note: Block.Note, ink: Ink, dismiss: () -> Unit) {
    ModalBottomSheet(onDismissRequest = dismiss) {
        Row(Modifier.fillMaxWidth().padding(horizontal = 20.dp)) {
            Text("Footnote ${note.number}", Modifier.weight(1f).semantics { heading() }, style = MaterialTheme.typography.titleLarge)
            TextButton(dismiss) { Text("Close") }
        }
        SelectionContainer {
            Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(20.dp), verticalArrangement = Arrangement.spacedBy(BLOCK_GAP)) {
                Blocks(note.blocks, ink, 0)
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
