package ai.caudra.android.chat

import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.AccountTree
import androidx.compose.material.icons.rounded.Build
import androidx.compose.material.icons.rounded.Cancel
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.Checklist
import androidx.compose.material.icons.rounded.Code
import androidx.compose.material.icons.rounded.Delete
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.Extension
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.Image
import androidx.compose.material.icons.rounded.Language
import androidx.compose.material.icons.rounded.Layers
import androidx.compose.material.icons.rounded.Psychology
import androidx.compose.material.icons.rounded.RadioButtonChecked
import androidx.compose.material.icons.rounded.RadioButtonUnchecked
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material.icons.rounded.WarningAmber
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

private const val PEEK_LINES = 40
private const val PEEK_FILES = 6
private const val TAIL_LINES = 12
private const val LABEL_SHARE = 0.35f
private const val MATCH_ALPHA = 0.35f
private const val DARK_LUMINANCE = 0.5f
private const val SHOW_DETAILS = "Show details"
private const val HIDE_DETAILS = "Hide details"
private const val EXPANDED = "expanded"
private const val COLLAPSED = "collapsed"
private const val NO_OUTPUT = "No output"
private const val LIVE_OUTPUT = "Output so far"
private const val STANDARD_ERROR = "Standard error"
private const val STANDARD_OUTPUT = "Standard output"
private const val SHOW_RAW = "Show raw"
private const val SHOW_FILTERED = "Show filtered"
private const val OUTPUT_LIMIT = "Stopped after printing more than the output limit."
private const val PROPOSED = "Proposed change"
private const val NOT_APPLIED = "Not applied"
private const val PARTIAL = "Partial diff"
private const val PRINTED = "Printed"
private const val RETURNED = "Returned"
private const val COMMAND = "Command"
private const val SNIPPET = "Snippet"
private const val COPY_COMMAND = "Copy command"
private const val COPY_SNIPPET = "Copy snippet"
private const val RETURNED_ERROR = "Returned an error"
private const val URGENT = "High"
private const val ADDED_MARK = "+"
private const val REMOVED_MARK = "−"
private val SNIPPET_TOOLS = setOf("code", "python_execution")
private const val MCP_PREFIX = "mcp__"
private const val GAP_MARK = "⋯"
private val ADDED_LIGHT = Color(0xFF15803D)
private val ADDED_DARK = Color(0xFF86EFAC)
private val REMOVED_LIGHT = Color(0xFFB91C1C)
private val REMOVED_DARK = Color(0xFFFCA5A5)
private val ADDED_BACKGROUND = Color(0x2610B981)
private val REMOVED_BACKGROUND = Color(0x26EF4444)
private val WARNING_LIGHT = Color(0xFFB45309)
private val WARNING_DARK = Color(0xFFFBBF24)
private val MONO = TextStyle(fontFamily = FontFamily.Monospace, textDirection = TextDirection.Ltr)
private val GUTTER = 40.dp
private val BODY_INDENT = 42.dp

internal data class DiffPalette(val added: Color, val removed: Color, val addedBackground: Color, val removedBackground: Color, val muted: Color)

@Composable
private fun dark() = MaterialTheme.colorScheme.background.luminance() < DARK_LUMINANCE

@Composable
internal fun diffPalette(): DiffPalette {
    val dark = dark()
    return DiffPalette(
        if (dark) ADDED_DARK else ADDED_LIGHT,
        if (dark) REMOVED_DARK else REMOVED_LIGHT,
        ADDED_BACKGROUND,
        REMOVED_BACKGROUND,
        MaterialTheme.colorScheme.onSurfaceVariant,
    )
}

@Composable
private fun warningColor() = if (dark()) WARNING_DARK else WARNING_LIGHT

internal fun patchText(text: String, palette: DiffPalette): AnnotatedString = buildAnnotatedString {
    text.split('\n').forEachIndexed { index, line ->
        if (index > 0) append('\n')
        val style = when {
            line.startsWith("@@") -> SpanStyle(color = palette.muted)
            line.startsWith('+') -> SpanStyle(color = palette.added, background = palette.addedBackground)
            line.startsWith('-') -> SpanStyle(color = palette.removed, background = palette.removedBackground)
            else -> null
        }
        if (style == null) append(line) else withStyle(style) { append(line) }
    }
}

private fun counted(count: Int, one: String, many: String) = "$count ${if (count == 1) one else many}"

private fun moreLines(count: Int) = "Show ${counted(count, "more line", "more lines")}"

private fun earlierLines(count: Int) = "Show ${counted(count, "earlier line", "earlier lines")}"

private fun moreFiles(count: Int) = "Show ${counted(count, "more file", "more files")}"

private fun notShown(count: Int) = "${counted(count, "more line", "more lines")} not shown"

private fun rangeLine(start: Int, count: Int, total: Int) =
    if (count == 0) counted(total, "line in file", "lines in file") else "Lines $start–${start + count - 1} of $total"

private fun searchCounts(body: ToolBody.Search): String {
    val capped = body.scanned?.let { " · capped after ${counted(it, "file", "files")} searched" }.orEmpty()
    return "${counted(body.matches, "match", "matches")} in ${counted(body.fileCount, "file", "files")}$capped"
}

private fun toolIcon(call: ToolCall): ImageVector = when {
    call.shell -> Icons.Rounded.Terminal
    call.tool == "todo_write" -> Icons.Rounded.Checklist
    call.tool == "batch" -> Icons.Rounded.Layers
    call.tool in SNIPPET_TOOLS -> Icons.Rounded.Code
    call.tool == "task" || call.tool == "task_control" -> Icons.Rounded.AccountTree
    call.tool == "file_index" -> Icons.Rounded.FolderOpen
    call.tool == "view_image" || call.body is ToolBody.Media -> Icons.Rounded.Image
    call.tool?.startsWith(MCP_PREFIX) == true -> Icons.Rounded.Extension
    else -> when (call.kind) {
        "read" -> Icons.Rounded.Description
        "edit" -> Icons.Rounded.Edit
        "delete" -> Icons.Rounded.Delete
        "search" -> Icons.Rounded.Search
        "execute" -> Icons.Rounded.Terminal
        "think" -> Icons.Rounded.Psychology
        "fetch" -> Icons.Rounded.Language
        else -> Icons.Rounded.Build
    }
}

private fun nestedTone(status: ToolStatus) = when (status) {
    ToolStatus.Pending, ToolStatus.Running -> ToolTone.Busy
    ToolStatus.Done -> ToolTone.Done
    ToolStatus.Failed -> ToolTone.Failed
}

private fun nestedState(status: ToolStatus) = when (status) {
    ToolStatus.Pending -> "Waiting"
    ToolStatus.Running -> "Running"
    ToolStatus.Done -> "Done"
    ToolStatus.Failed -> "Failed"
}

@Composable
internal fun ToolCard(call: ToolCall, read: suspend (OutputRef) -> List<OutputSection>) {
    val summary = remember(call) { call.summary() }
    var choice by rememberSaveable(call.key) { mutableStateOf<Boolean?>(null) }
    val open = call.expandable && (choice ?: call.opensByDefault())
    Column(Modifier.fillMaxWidth().animateContentSize(), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        CardHeader(call, summary, open, if (call.expandable) ({ choice = !open }) else null)
        if (open) CardBody(call, read)
    }
}

@Composable
private fun CardHeader(call: ToolCall, summary: ToolSummary, open: Boolean, toggle: (() -> Unit)?) {
    val colors = MaterialTheme.colorScheme
    val state = if (toggle == null) summary.state else "${summary.state}, ${if (open) EXPANDED else COLLAPSED}"
    val tap = if (toggle == null) Modifier else Modifier.clickable(onClickLabel = if (open) HIDE_DETAILS else SHOW_DETAILS, role = Role.Button, onClick = toggle)
    val command = if (call.shell && call.script != null) shellText(summary.target) else null
    val headline = buildAnnotatedString {
        summary.verb?.let {
            withStyle(SpanStyle(fontWeight = FontWeight.SemiBold, color = colors.onSurface)) { append(it) }
            if (summary.target.isNotEmpty()) append(' ')
        }
        if (command == null) append(summary.target) else withStyle(SpanStyle(fontFamily = FontFamily.Monospace)) { append(command) }
    }
    val detailColor = when (summary.tone) {
        ToolTone.Warning -> warningColor()
        ToolTone.Failed -> colors.error
        else -> colors.onSurfaceVariant
    }
    Row(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp)).semantics(mergeDescendants = true) { stateDescription = state }
            .then(tap).heightIn(min = 48.dp).padding(vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Box(Modifier.size(30.dp).clip(CircleShape).background(colors.surfaceContainerHigh), contentAlignment = Alignment.Center) {
            Icon(toolIcon(call), null, Modifier.size(16.dp), tint = colors.onSurfaceVariant)
        }
        Column(Modifier.weight(1f)) {
            Text(
                headline,
                style = MaterialTheme.typography.bodyMedium,
                color = colors.onSurfaceVariant,
                maxLines = if (command != null) 1 else if (open) 3 else 1,
                overflow = TextOverflow.Ellipsis,
            )
            summary.detail?.let { Text(it, style = MaterialTheme.typography.labelSmall, color = detailColor, maxLines = 1, overflow = TextOverflow.Ellipsis) }
        }
        if (summary.added != null && summary.removed != null) DiffCount(summary.added, summary.removed)
        StatusMark(summary.tone, 14.dp)
        if (toggle != null) Icon(if (open) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore, null, Modifier.size(18.dp), tint = colors.onSurfaceVariant)
    }
}

@Composable
private fun StatusMark(tone: ToolTone, size: Dp) {
    val colors = MaterialTheme.colorScheme
    val icon = Modifier.size(size + 4.dp)
    when (tone) {
        ToolTone.Busy -> CircularProgressIndicator(Modifier.size(size), strokeWidth = 2.dp)
        ToolTone.Done -> Icon(Icons.Rounded.Check, null, icon, tint = colors.primary)
        ToolTone.Warning -> Icon(Icons.Rounded.WarningAmber, null, icon, tint = warningColor())
        ToolTone.Failed -> Icon(Icons.Rounded.ErrorOutline, null, icon, tint = colors.error)
    }
}

@Composable
private fun DiffCount(added: Int, removed: Int) {
    val palette = diffPalette()
    Row(
        Modifier.clearAndSetSemantics { contentDescription = "${counted(added, "line", "lines")} added, $removed removed" },
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        if (added > 0) Text("$ADDED_MARK$added", style = MaterialTheme.typography.labelMedium.merge(MONO), color = palette.added)
        if (removed > 0) Text("$REMOVED_MARK$removed", style = MaterialTheme.typography.labelMedium.merge(MONO), color = palette.removed)
    }
}

@Composable
private fun CardBody(call: ToolCall, read: suspend (OutputRef) -> List<OutputSection>) {
    val body = call.body
    val snippet = call.tool in SNIPPET_TOOLS
    val wide = call.shell || body is ToolBody.Media && body.image != null
    Surface(Modifier.fillMaxWidth().padding(start = if (wide) 0.dp else BODY_INDENT), shape = RoundedCornerShape(16.dp), color = MaterialTheme.colorScheme.surfaceContainerLow) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            call.script?.takeUnless { body is ToolBody.Snippet && body.source != null }?.let {
                if (call.shell) SelectionContainer { ShellCommand(it, call.scriptPreview) }
                else CodeBlock(Block.Code(if (snippet) SNIPPET else COMMAND, it), if (snippet) COPY_SNIPPET else COPY_COMMAND)
            }
            when {
                call.deferred != null -> OutputReader(call.summary().headline, call.deferred, read)
                body != null -> SelectionContainer { Column(verticalArrangement = Arrangement.spacedBy(10.dp)) { BodyView(body, 0) } }
                call.output != null && call.previewOnly && call.status == ToolStatus.Running -> LiveTail(call.output, call.liveLines)
                call.output != null -> SelectionContainer { TextLines(remember(call.output) { clipOf(call.output) }, mono = true) }
            }
        }
    }
}

@Composable
private fun ShellCommand(command: String, preview: Boolean) {
    val colors = MaterialTheme.colorScheme
    Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(12.dp), color = colors.surfaceContainerHigh) {
        Column(Modifier.padding(horizontal = 12.dp).padding(bottom = 12.dp)) {
            DisableSelection {
                Row(Modifier.fillMaxWidth().heightIn(min = 40.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(if (preview) "Command preview" else COMMAND, Modifier.weight(1f), style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant)
                    if (!preview) CopyCode(COPY_COMMAND, command)
                }
            }
            Text(shellText(command), style = MaterialTheme.typography.bodySmall.merge(MONO))
        }
    }
}

@Composable
private fun LiveTail(output: String, lines: Int?) {
    val tail = remember(output) { tailOf(output) }
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        CircularProgressIndicator(Modifier.size(10.dp), strokeWidth = 1.5.dp)
        Muted(LIVE_OUTPUT)
    }
    val last = tail.lines.takeLast(TAIL_LINES)
    if (lines != null && lines > last.size) Muted("Last ${last.size} of $lines lines")
    SelectionContainer { MonoBlock(last.joinToString("\n"), shell = true) }
}

@Composable
private fun BodyView(body: ToolBody, depth: Int) {
    when (body) {
        is ToolBody.Text -> TextLines(body.text, mono = !body.prose)
        is ToolBody.Read -> {
            PathRow(body.path, Icons.Rounded.Description, rangeLine(body.start, body.text.lines.size + body.text.hidden, body.total))
            NumberedLines(body.text, body.start)
        }
        is ToolBody.Changes -> ChangesView(body)
        is ToolBody.Search -> SearchView(body)
        is ToolBody.Shell -> ShellView(body, nested = depth > 0)
        is ToolBody.Todos -> TodoView(body.items)
        is ToolBody.Tasks -> TasksView(body.items)
        is ToolBody.Calls -> CallsView(body.calls, body.note, depth)
        is ToolBody.Snippet -> SnippetView(body, depth)
        is ToolBody.Entries -> EntriesView(body)
        is ToolBody.Fields -> FieldsView(body)
        is ToolBody.Media -> if (body.image != null) ToolImagePreview(body) else PathRow(body.caption, Icons.Rounded.Image, null)
    }
}

@Composable
private fun Muted(text: String, color: Color = MaterialTheme.colorScheme.onSurfaceVariant) {
    Text(text, style = MaterialTheme.typography.bodySmall, color = color)
}

@Composable
private fun Heading(text: String, color: Color = MaterialTheme.colorScheme.onSurfaceVariant) {
    Text(text, style = MaterialTheme.typography.labelMedium, color = color)
}

@Composable
private fun Pill(text: String) {
    Surface(shape = CircleShape, color = MaterialTheme.colorScheme.surfaceContainerHighest) {
        Text(text, Modifier.padding(horizontal = 8.dp, vertical = 2.dp), style = MaterialTheme.typography.labelSmall, maxLines = 1)
    }
}

@Composable
private fun More(label: String, show: () -> Unit) {
    DisableSelection { TextButton(show) { Text(label) } }
}

@Composable
private fun Peek(count: Int, hidden: Int, limit: Int = PEEK_LINES, fromEnd: Boolean = false, more: (Int) -> String = ::moreLines,
    content: @Composable (Int, Int) -> Unit) {
    var all by rememberSaveable { mutableStateOf(false) }
    val shown = if (all) count else minOf(count, limit)
    val from = if (fromEnd) count - shown else 0
    val folded = count - shown
    if (fromEnd && folded > 0) More(earlierLines(folded)) { all = true }
    if (fromEnd && hidden > 0 && folded == 0) Muted(notShown(hidden))
    content(from, from + shown)
    if (!fromEnd && folded > 0) More(more(folded)) { all = true }
    if (!fromEnd && hidden > 0 && folded == 0) Muted(notShown(hidden))
}

@Composable
private fun MonoBlock(text: String, modifier: Modifier = Modifier, shell: Boolean = false) {
    Surface(modifier.fillMaxWidth(), shape = RoundedCornerShape(10.dp), color = MaterialTheme.colorScheme.surfaceContainerHigh) {
        Text(if (shell) shellText(text, output = true) else AnnotatedString(text), Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
            style = MaterialTheme.typography.bodySmall.merge(MONO))
    }
}

@Composable
private fun TextLines(clip: Clip, mono: Boolean, shell: Boolean = false) {
    if (clip.lines.isEmpty()) return
    Peek(clip.lines.size, clip.hidden, fromEnd = shell) { from, to ->
        val text = clip.lines.subList(from, to).joinToString("\n")
        if (mono) MonoBlock(text, shell = shell) else Text(text, style = MaterialTheme.typography.bodyMedium)
    }
}

@Composable
private fun CodeLine(number: Int?, text: String, color: Color, background: Color = Color.Transparent, mark: String? = null) {
    val style = MaterialTheme.typography.bodySmall.merge(MONO)
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Row(Modifier.fillMaxWidth().background(background).padding(horizontal = 6.dp)) {
        DisableSelection {
            Text(number?.toString().orEmpty(), Modifier.width(GUTTER).padding(end = 6.dp), style = style, color = muted, textAlign = TextAlign.End, maxLines = 1)
            if (mark != null) Text(mark, Modifier.width(12.dp), style = style, color = color)
        }
        Text(text, Modifier.weight(1f), style = style, color = color)
    }
}

@Composable
private fun GapLine(text: String) {
    Text(
        text,
        Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surfaceContainerHighest).padding(horizontal = 12.dp, vertical = 2.dp),
        style = MaterialTheme.typography.labelSmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
    )
}

@Composable
private fun LinesSurface(content: @Composable () -> Unit) {
    Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(10.dp), color = MaterialTheme.colorScheme.surfaceContainerHigh) {
        Column(Modifier.padding(vertical = 6.dp)) { content() }
    }
}

@Composable
private fun NumberedLines(clip: Clip, start: Int) {
    if (clip.lines.isEmpty()) return
    val color = MaterialTheme.colorScheme.onSurface
    Peek(clip.lines.size, clip.hidden) { from, to ->
        LinesSurface { for (index in from until to) CodeLine(start + index, clip.lines[index], color) }
    }
}

@Composable
private fun PathRow(path: String, icon: ImageVector, detail: String?) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        Icon(icon, null, Modifier.size(14.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
        Text(path, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.labelMedium.merge(MONO), maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
        detail?.let { Muted(it) }
    }
}

@Composable
private fun ChangesView(body: ToolBody.Changes) {
    if (body.proposed) Muted(PROPOSED)
    if (!body.applied) Muted(NOT_APPLIED, warningColor())
    Peek(body.files.size, 0, PEEK_FILES, more = ::moreFiles) { from, to ->
        for (index in from until to) key(index) { FileDiff(body.files[index]) }
    }
}

@Composable
private fun FileDiff(file: FileChange) {
    val palette = diffPalette()
    val plain = MaterialTheme.colorScheme.onSurface
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Box(Modifier.weight(1f)) { PathRow(file.path, Icons.Rounded.Description, null) }
            DiffCount(file.added, file.removed)
        }
        if (file.partial) Muted(PARTIAL)
        if (file.lines.isNotEmpty()) Peek(file.lines.size, file.hidden) { from, to ->
            LinesSurface {
                for (index in from until to) {
                    val line = file.lines[index]
                    when (line.mark) {
                        Mark.Gap -> GapLine(line.text)
                        Mark.Added -> CodeLine(line.number, line.text, palette.added, palette.addedBackground, ADDED_MARK)
                        Mark.Removed -> CodeLine(line.number, line.text, palette.removed, palette.removedBackground, REMOVED_MARK)
                        Mark.Context -> CodeLine(line.number, line.text, plain, mark = " ")
                    }
                }
            }
        }
    }
}

@Composable
private fun SearchView(body: ToolBody.Search) {
    val colors = MaterialTheme.colorScheme
    Muted(searchCounts(body))
    Peek(body.files.size, 0, PEEK_FILES, more = ::moreFiles) { from, to ->
        for (index in from until to) key(index) {
            val file = body.files[index]
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                PathRow(file.path, Icons.Rounded.Description, null)
                LinesSurface {
                    for (line in file.lines) {
                        if (line.gap) GapLine(GAP_MARK)
                        if (line.match) CodeLine(line.number, line.text, colors.onSurface, colors.primaryContainer.copy(alpha = MATCH_ALPHA))
                        else CodeLine(line.number, line.text, colors.onSurfaceVariant)
                    }
                }
            }
        }
    }
    if (body.hidden > 0) Muted(notShown(body.hidden))
}

@Composable
private fun ShellView(body: ToolBody.Shell, nested: Boolean) {
    var raw by rememberSaveable { mutableStateOf(false) }
    if (nested) body.exitLabel()?.let { Heading(it, warningColor()) }
    body.workdir?.let { PathRow(it, Icons.Rounded.Folder, null) }
    body.saved?.let { saved ->
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("Filtered · $saved% smaller", Modifier.weight(1f), style = MaterialTheme.typography.bodySmall)
            More(if (raw) SHOW_FILTERED else SHOW_RAW) { raw = !raw }
        }
    }
    val filtered = body.filtered?.takeUnless { raw }
    when {
        filtered != null && filtered.lines.isEmpty() -> Muted("No output after filtering")
        filtered != null -> TextLines(filtered, mono = true, shell = true)
        body.stdout.lines.isEmpty() && body.stderr.lines.isEmpty() -> Muted(NO_OUTPUT)
        else -> {
            if (body.stdout.lines.isNotEmpty()) {
                Heading(STANDARD_OUTPUT)
                TextLines(body.stdout, mono = true, shell = true)
            }
            if (body.stderr.lines.isNotEmpty()) {
                Heading(STANDARD_ERROR, MaterialTheme.colorScheme.error)
                TextLines(body.stderr, mono = true, shell = true)
            }
        }
    }
    body.cuts.forEach { Muted(it, warningColor()) }
    if (body.limited) Muted(OUTPUT_LIMIT, warningColor())
}

@Composable
private fun TodoView(items: List<Todo>) {
    val colors = MaterialTheme.colorScheme
    Muted("${items.count { it.state == TodoState.Done }} of ${items.size} done")
    items.forEach { item ->
        val (icon, tint, state) = when (item.state) {
            TodoState.Pending -> Triple(Icons.Rounded.RadioButtonUnchecked, colors.onSurfaceVariant, "Pending")
            TodoState.Active -> Triple(Icons.Rounded.RadioButtonChecked, colors.primary, "In progress")
            TodoState.Done -> Triple(Icons.Rounded.CheckCircle, colors.primary, "Done")
            TodoState.Cancelled -> Triple(Icons.Rounded.Cancel, colors.onSurfaceVariant, "Cancelled")
        }
        val finished = item.state == TodoState.Done || item.state == TodoState.Cancelled
        Row(
            Modifier.fillMaxWidth().semantics(mergeDescendants = true) { stateDescription = state },
            horizontalArrangement = Arrangement.spacedBy(10.dp),
            verticalAlignment = Alignment.Top,
        ) {
            Icon(icon, null, Modifier.size(18.dp), tint = tint)
            Text(
                item.text,
                Modifier.weight(1f),
                style = MaterialTheme.typography.bodyMedium,
                color = if (finished) colors.onSurfaceVariant else colors.onSurface,
                fontWeight = if (item.state == TodoState.Active) FontWeight.Medium else null,
                textDecoration = if (finished) TextDecoration.LineThrough else null,
            )
            if (item.urgent && !finished) Pill(URGENT)
        }
    }
}

@Composable
private fun TasksView(items: List<TaskItem>) {
    items.forEach { task ->
        Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(task.label, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
                if (task.state.isNotEmpty()) Pill(task.state)
            }
            task.result?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 3, overflow = TextOverflow.Ellipsis) }
        }
    }
}

@Composable
private fun CallsView(calls: List<NestedCall>, note: String?, depth: Int) {
    if (calls.isEmpty()) {
        note?.let { Muted(it) }
        return
    }
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        calls.forEachIndexed { index, call -> key(index) { NestedRow(call, depth, showPreview = index == 0) } }
    }
}

@Composable
private fun NestedRow(call: NestedCall, depth: Int, showPreview: Boolean) {
    val colors = MaterialTheme.colorScheme
    val expandable = call.body != null || call.script != null || call.error != null
    var choice by rememberSaveable { mutableStateOf<Boolean?>(null) }
    val open = choice ?: (call.status == ToolStatus.Failed || showPreview && call.body is ToolBody.Media && call.body.image != null)
    val shown = expandable && open
    val tap = if (expandable) Modifier.clickable(onClickLabel = if (shown) HIDE_DETAILS else SHOW_DETAILS, role = Role.Button) { choice = !open } else Modifier
    val state = nestedState(call.status).let { if (expandable) "$it, ${if (shown) EXPANDED else COLLAPSED}" else it }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        DisableSelection {
            Row(
                Modifier.fillMaxWidth().clip(RoundedCornerShape(8.dp)).semantics(mergeDescendants = true) { stateDescription = state }
                    .then(tap).heightIn(min = 48.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Box(Modifier.size(20.dp), contentAlignment = Alignment.Center) { StatusMark(nestedTone(call.status), 12.dp) }
                Text(
                    remember(call.name, call.summary) { call.heading() },
                    Modifier.weight(1f),
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.onSurfaceVariant,
                    maxLines = if (shown) 3 else 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (expandable) Icon(if (shown) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore, null, Modifier.size(16.dp), tint = colors.onSurfaceVariant)
            }
        }
        if (shown) Column(Modifier.padding(start = 28.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            call.script?.let {
                if (call.name == "shell" || call.body is ToolBody.Shell) ShellCommand(it, call.scriptPreview) else MonoBlock(it)
            }
            call.body?.let { BodyView(it, depth + 1) }
            call.error?.let { Muted(it, colors.error) }
        }
    }
}

@Composable
private fun SnippetView(body: ToolBody.Snippet, depth: Int) {
    body.source?.let { CodeBlock(Block.Code(SNIPPET, it), COPY_SNIPPET) }
    CallsView(body.calls, null, depth)
    body.printed?.let {
        Heading(PRINTED)
        TextLines(it, mono = true)
    }
    body.returned?.let {
        Heading(RETURNED)
        TextLines(it, mono = true)
    }
    body.ending?.let { Muted(it, MaterialTheme.colorScheme.error) }
}

@Composable
private fun EntriesView(body: ToolBody.Entries) {
    if (body.path.isNotEmpty()) PathRow(body.path, Icons.Rounded.FolderOpen, null)
    if (body.names.isNotEmpty()) Peek(body.names.size, body.hidden) { from, to ->
        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            for (index in from until to) {
                val name = body.names[index]
                PathRow(name, if (name.endsWith('/')) Icons.Rounded.Folder else Icons.Rounded.Description, null)
            }
        }
    }
    body.outline?.let { TextLines(it, mono = true) }
}

@Composable
private fun FieldsView(body: ToolBody.Fields) {
    body.title?.let { Text(it, style = MaterialTheme.typography.titleSmall) }
    if (body.failed) Muted(RETURNED_ERROR, MaterialTheme.colorScheme.error)
    body.fields.forEach { field ->
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Text(field.label, Modifier.weight(LABEL_SHARE), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Text(field.value, Modifier.weight(1f - LABEL_SHARE), style = MaterialTheme.typography.bodySmall)
        }
    }
    body.text?.let { TextLines(it, mono = false) }
}
