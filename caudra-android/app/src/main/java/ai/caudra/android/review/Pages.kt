package ai.caudra.android.review

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.OpenInNew
import androidx.compose.material.icons.rounded.AutoFixHigh
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.UnfoldMore
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp

private const val LOADING_COMMIT = "Reading the commit"
private const val LOADING_FILES = "Reading the changed files"
private const val LOADING_DIFF = "Reading the diff"
private const val NO_FILES = "No files changed."
private const val BINARY = "Binary file, which has no line diff."
private const val NO_CHANGES = "No line changes."
private const val NOT_CLONED = "not in this shallow clone"
private const val DRAFT_FIX = "Draft a fix"
private const val ASK = "Ask about these changes"
private const val SPAN_KIND_WHITESPACE = "w"
private val addedTint = Color(0xFF10B981)
private val removedTint = Color(0xFFEF4444)
private const val LINE_ALPHA = 0.14f
private const val SPAN_ALPHA = 0.32f
private const val WHITESPACE_ALPHA = 0.2f

@Composable
internal fun CommitView(
    git: GitApi, page: CommitPage, refresh: Int, bottom: PaddingValues, open: (Page) -> Unit, copy: (String) -> Unit,
) {
    var attempt by remember { mutableIntStateOf(0) }
    val state = rememberLoad(page.id, refresh, attempt) { git.commit(page.id) }
    val context = LocalContext.current
    val links = LocalUriHandler.current
    Loaded(state, LOADING_COMMIT, retry = { attempt++ }) { detail ->
        val commit = detail.commit
        LazyColumn(Modifier.fillMaxSize(), contentPadding = bottom) {
            item(key = "summary") {
                SelectionContainer {
                    Column(Modifier.padding(horizontal = 20.dp, vertical = 16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                        Text(commit.summary, style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.SemiBold)
                        val refs = shownRefs(commit.refs)
                        if (refs.isNotEmpty()) {
                            Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                refs.forEach { RefChip(it, null) }
                            }
                        }
                        commit.body?.takeIf { it.isNotBlank() }?.let { Text(it, style = MaterialTheme.typography.bodyMedium) }
                    }
                }
            }
            item(key = "facts") {
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Row(Modifier.fillMaxWidth().padding(start = 20.dp, end = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                        Text("Commit", Modifier.width(LABEL_WIDTH), color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium)
                        Text(shortHash(commit.id), Modifier.weight(1f), fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodyMedium)
                        IconButton(onClick = { copy(commit.id) }) { Icon(Icons.Rounded.ContentCopy, "Copy hash") }
                    }
                    Fact("Author", "${commit.author} <${commit.email}>")
                    Fact("Date", "${absoluteTime(commit.committed, context)} (${relativeTime(commit.committed)})")
                    detail.origin?.let { Fact("Session", it.title) }
                    if (commit.parents.isNotEmpty()) {
                        Row(Modifier.fillMaxWidth().padding(start = 20.dp, end = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                            Text("Parents", Modifier.width(LABEL_WIDTH), color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium)
                            if (commit.boundary) {
                                Text("${commit.parents.joinToString(", ") { shortHash(it) }} ($NOT_CLONED)", style = MaterialTheme.typography.bodyMedium)
                            } else {
                                Row(Modifier.horizontalScroll(rememberScrollState())) {
                                    commit.parents.forEach { parent ->
                                        TextButton(onClick = { open(CommitPage(parent)) }, modifier = Modifier.semantics { contentDescription = "Parent ${shortHash(parent)}" }) {
                                            Text(shortHash(parent), fontFamily = FontFamily.Monospace)
                                        }
                                    }
                                }
                            }
                        }
                    }
                    detail.webUrl?.let { url ->
                        TextButton(onClick = { links.openUri(url) }, modifier = Modifier.padding(start = 8.dp)) {
                            Icon(Icons.AutoMirrored.Rounded.OpenInNew, null, Modifier.size(18.dp))
                            Text("Open on the code host", Modifier.padding(start = 8.dp))
                        }
                    }
                }
            }
            files(detail.files, open) { DiffPage(DiffQuery.commit(it, commit.id), "commit ${commit.id}") }
        }
    }
}

private fun LazyListScope.files(list: FileList, open: (Page) -> Unit, page: (ChangedFile) -> Page) {
    item(key = "files") { SectionTitle("Changed files (${list.total})") }
    if (list.files.isEmpty()) item(key = "none") { Notice(NO_FILES, Modifier.padding(horizontal = 16.dp)) }
    items(list.files, key = { "file:${it.path}" }) { file -> FileRow(file, null) { open(page(file)) } }
    if (list.truncated) {
        item(key = "truncated") {
            Notice("Showing ${list.files.size} of ${plural(list.total, "file")}.", Modifier.padding(16.dp), Tone.Warning)
        }
    }
}

@Composable
internal fun RangeView(git: GitApi, page: RangePage, refresh: Int, bottom: PaddingValues, open: (Page) -> Unit) {
    var attempt by remember { mutableIntStateOf(0) }
    val state = rememberLoad(page, refresh, attempt) { git.range(page.base, page.revision) }
    Loaded(state, LOADING_FILES, retry = { attempt++ }) { list ->
        LazyColumn(Modifier.fillMaxSize(), contentPadding = bottom) {
            item(key = "range") {
                Text(
                    "${shortHash(page.base)}..${shortHash(page.revision)}", Modifier.padding(start = 20.dp, top = 16.dp),
                    fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            files(list, open) {
                DiffPage(DiffQuery.range(it, page.base, page.revision), "${shortHash(page.base)}..${shortHash(page.revision)}")
            }
        }
    }
}

private sealed interface DiffRead {
    data class Lines(val diff: FileDiff) : DiffRead
    data class Summary(val text: String) : DiffRead
}

private suspend fun verify(git: GitApi, page: DiffPage) {
    if (!page.uncommitted) return
    if (page.head == null) error(Notes.NO_REVISION)
    val now = git.checkout()
    if (now.head != page.head || now.branch != page.branch || now.status.branch != page.branch) {
        error(Notes.MOVED)
    }
}

@Composable
internal fun DiffView(git: GitApi, page: DiffPage, refresh: Int, bottom: PaddingValues, draft: (String) -> Unit) {
    var attempt by remember { mutableIntStateOf(0) }
    val path = page.query.path
    val state = rememberLoad(page, refresh, attempt) {
        verify(git, page)
        val read = if (summarized(path)) DiffRead.Summary(git.summary(page.query)) else DiffRead.Lines(git.diff(page.query))
        verify(git, page)
        read
    }
    Loaded(state, LOADING_DIFF, retry = { attempt++ }) { read ->
        when (read) {
            is DiffRead.Summary -> LazyColumn(Modifier.fillMaxSize(), contentPadding = bottom) {
                item {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                        SelectionContainer { Text(read.text, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall) }
                        TextButton(onClick = { draft(summaryBlock(path, read.text)) }) {
                            Icon(Icons.Rounded.AutoFixHigh, null, Modifier.size(18.dp))
                            Text(ASK, Modifier.padding(start = 8.dp))
                        }
                    }
                }
            }
            is DiffRead.Lines -> Lines(read.diff, page, bottom, draft)
        }
    }
}

@Composable
private fun Lines(diff: FileDiff, page: DiffPage, bottom: PaddingValues, draft: (String) -> Unit) {
    var opened by rememberSaveable(page) { mutableStateOf(emptyList<String>()) }
    val lines = remember(diff, opened) { diffLines(diff, opened.toSet()) }
    when {
        diff.binary -> Notice(BINARY, Modifier.padding(16.dp))
        lines.isEmpty() -> Notice(NO_CHANGES, Modifier.padding(16.dp))
        else -> LazyColumn(Modifier.fillMaxSize(), contentPadding = bottom) {
            diff.from?.let { from -> item(key = "renamed") { Fact("Renamed", "$from → ${diff.path}", mono = true) } }
            items(lines, key = { it.key }, contentType = { it::class }) { line ->
                when (line) {
                    is DiffLine.Header -> HunkHeader(line) {
                        hunkPreview(diff, diff.hunks!![line.hunk])?.let { draft(fixDraft(diff.path, it, page.revision)) }
                    }
                    is DiffLine.Fold -> FoldRow(line) { opened = opened + line.key }
                    is DiffLine.Text -> TextLine(line)
                }
            }
        }
    }
}

@Composable
private fun HunkHeader(line: DiffLine.Header, fix: () -> Unit) {
    Surface(color = MaterialTheme.colorScheme.surfaceContainerHigh, modifier = Modifier.fillMaxWidth()) {
        Row(Modifier.padding(start = 12.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(
                line.text, Modifier.weight(1f), fontFamily = FontFamily.Monospace, maxLines = 1,
                style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            TextButton(onClick = fix) {
                Icon(Icons.Rounded.AutoFixHigh, null, Modifier.size(16.dp))
                Text(DRAFT_FIX, Modifier.padding(start = 6.dp), style = MaterialTheme.typography.labelMedium)
            }
        }
    }
}

@Composable
private fun FoldRow(line: DiffLine.Fold, unfold: () -> Unit) {
    Surface(onClick = unfold, color = MaterialTheme.colorScheme.surfaceContainer, modifier = Modifier.fillMaxWidth()) {
        Row(Modifier.heightIn(min = 44.dp).padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
            Icon(Icons.Rounded.UnfoldMore, null, Modifier.size(16.dp), tint = MaterialTheme.colorScheme.primary)
            Text(
                "Show ${plural(line.count, "unchanged line")}", Modifier.padding(start = 8.dp),
                style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary,
            )
        }
    }
}

private fun highlighted(line: DiffLine.Text, tint: Color): AnnotatedString = buildAnnotatedString {
    var at = 0
    line.spans.sortedBy { it.start }.forEach { span ->
        val start = span.start.coerceIn(at, line.text.length)
        val end = span.end.coerceIn(start, line.text.length)
        append(line.text.substring(at, start))
        val alpha = if (span.kind == SPAN_KIND_WHITESPACE) WHITESPACE_ALPHA else SPAN_ALPHA
        withStyle(SpanStyle(background = tint.copy(alpha = alpha))) { append(line.text.substring(start, end)) }
        at = end
    }
    append(line.text.substring(at))
}

@Composable
private fun TextLine(line: DiffLine.Text) {
    val tint = when (line.kind) {
        LineKind.Added -> addedTint
        LineKind.Removed -> removedTint
        LineKind.Context -> null
    }
    val sign = when (line.kind) {
        LineKind.Added -> "+"
        LineKind.Removed -> "−"
        LineKind.Context -> " "
    }
    val text = remember(line) { tint?.let { highlighted(line, it) } ?: AnnotatedString(line.text) }
    val describe = when (line.kind) {
        LineKind.Added -> "Added line ${line.new}"
        LineKind.Removed -> "Removed line ${line.old}"
        LineKind.Context -> "Line ${line.new}"
    }
    Row(
        Modifier.fillMaxWidth().background(tint?.copy(alpha = LINE_ALPHA) ?: Color.Transparent)
            .semantics(mergeDescendants = true) { contentDescription = "$describe: ${line.text}" },
    ) {
        Text(
            "${line.new ?: line.old}", Modifier.width(44.dp).padding(end = 6.dp), fontFamily = FontFamily.Monospace,
            style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.End,
        )
        Text(sign, Modifier.width(14.dp), fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall, color = tint ?: Color.Unspecified)
        Text(text, Modifier.weight(1f).padding(end = 8.dp), fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
    }
}
