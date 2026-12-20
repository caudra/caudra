package ai.caudra.android.review

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowForward
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.KeyboardArrowUp
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

private const val MAX_ROW_REFS = 2
private const val MAX_SEEK_PAGES = 20
private const val PREFETCH_ROWS = 20
private const val LOADING = "Reading history"
private const val LOADING_MORE = "Reading older commits"
private const val NO_COMMITS = "This branch has no commits yet."
private const val START = "Start of history"
private const val SHALLOW = "History is shallow: older commits were not cloned"
private const val OUTGOING = "Outgoing changes"
private const val INCOMING = "Incoming changes"
private const val REMOTE_ONLY = "Only on a remote"
private const val THIS_SESSION = "This session"
private const val NO_MATCH = "No loaded commit matches"
private const val SEEKING = "Searching older commits"

internal class GraphPages(private val git: GitApi, private val source: Source) {
    var items by mutableStateOf<List<GraphItem>>(emptyList())
        private set
    var origins by mutableStateOf<Map<String, Origin>>(emptyMap())
        private set
    var lanes by mutableIntStateOf(0)
        private set
    var next by mutableStateOf<Int?>(0)
        private set
    var head by mutableStateOf<String?>(null)
        private set
    var upstream by mutableStateOf<Upstream?>(null)
        private set
    var shallow by mutableStateOf(false)
        private set
    var loading by mutableStateOf(false)
        private set
    var error by mutableStateOf<String?>(null)
        private set

    private val reading = Mutex()

    suspend fun more() = reading.withLock {
        val offset = next ?: return@withLock
        loading = true
        error = null
        try {
            when (val page = load { git.graph(source, offset) }) {
                is Load.Done -> page.value.let {
                    if (offset == 0) {
                        head = it.head
                        upstream = it.upstream
                    }
                    items = items + it.items
                    origins = origins + it.origins
                    lanes = maxOf(lanes, it.maxLanes)
                    next = it.next
                    shallow = it.shallow
                }
                is Load.Failed -> error = page.message
                Load.Loading -> Unit
            }
        } finally {
            loading = false
        }
    }
}

internal fun markerLabel(kind: RowKind, upstream: String?) = when {
    kind == RowKind.Outgoing -> OUTGOING
    upstream != null -> "$INCOMING ($upstream)"
    else -> INCOMING
}

@Composable
internal fun GraphTab(
    pages: GraphPages, session: String, source: Source, choose: (Source) -> Unit, searching: Boolean,
    closeSearch: () -> Unit, list: LazyListState, bottom: PaddingValues, open: (Page) -> Unit,
) {
    val scope = rememberCoroutineScope()
    var query by rememberSaveable { mutableStateOf("") }
    var current by remember(pages) { mutableStateOf<Int?>(null) }
    var seeking by remember(pages) { mutableStateOf(false) }
    val matches by remember(pages) {
        derivedStateOf { if (query.isBlank()) emptyList() else pages.items.indices.filter { matches(pages.items[it], query) } }
    }
    val colors = LaneColors(MaterialTheme.colorScheme.surface.isDark(), MaterialTheme.colorScheme.surface)
    val width = lanesWidth(pages.lanes)

    LaunchedEffect(pages) { if (pages.items.isEmpty()) pages.more() }
    LaunchedEffect(pages, list) {
        snapshotFlow {
            val near = (list.layoutInfo.visibleItemsInfo.lastOrNull()?.index ?: 0) >= pages.items.size - PREFETCH_ROWS
            near to pages.items.size
        }
            .distinctUntilChanged().filter { (near, size) -> near && size > 0 && pages.error == null }
            .collect { pages.more() }
    }

    fun show(index: Int) {
        current = index
        scope.launch { list.animateScrollToItem(index) }
    }

    fun step(forward: Boolean) {
        val found = if (forward) matches.firstOrNull { it > (current ?: -1) } else matches.lastOrNull { it < (current ?: Int.MAX_VALUE) }
        if (found != null) return show(found)
        if (!forward || pages.next == null) {
            (if (forward) matches.firstOrNull() else matches.lastOrNull())?.let(::show)
            return
        }
        scope.launch {
            seeking = true
            try {
                for (attempt in 0 until MAX_SEEK_PAGES) {
                    if (pages.next == null || pages.error != null) break
                    pages.more()
                    matches.firstOrNull { it > (current ?: -1) }?.let { return@launch show(it) }
                }
                matches.firstOrNull()?.let(::show)
            } finally {
                seeking = false
            }
        }
    }

    Column(Modifier.fillMaxSize()) {
        if (searching) {
            Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 8.dp, top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                OutlinedTextField(
                    value = query, onValueChange = { query = it; current = null }, modifier = Modifier.weight(1f),
                    placeholder = { Text("Message, author or hash") }, singleLine = true, shape = RoundedCornerShape(24.dp),
                    leadingIcon = { Icon(Icons.Rounded.Search, null) },
                    trailingIcon = { IconButton(onClick = { query = ""; closeSearch() }) { Icon(Icons.Rounded.Close, "Close search") } },
                    supportingText = {
                        val position = current?.let { matches.indexOf(it) + 1 } ?: 0
                        val count = when {
                            seeking -> SEEKING
                            query.isBlank() -> ""
                            matches.isEmpty() -> NO_MATCH
                            else -> "$position/${matches.size}${if (pages.next == null) "" else "+"}"
                        }
                        Text(count, Modifier.semantics { contentDescription = count })
                    },
                )
                IconButton(onClick = { step(false) }, enabled = query.isNotBlank() && !seeking) {
                    Icon(Icons.Rounded.KeyboardArrowUp, "Previous match")
                }
                IconButton(onClick = { step(true) }, enabled = query.isNotBlank() && !seeking) {
                    Icon(Icons.Rounded.KeyboardArrowDown, "Next match")
                }
            }
        }
        Row(
            Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = 16.dp, vertical = 8.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Source.entries.forEach { entry ->
                FilterChip(selected = entry == source, onClick = { choose(entry) }, label = { Text(entry.label) })
            }
        }
        val error = pages.error
        when {
            pages.items.isEmpty() && error != null -> Notice(error, Modifier.padding(16.dp), Tone.Danger) { scope.launch { pages.more() } }
            pages.items.isEmpty() && pages.next != null -> Loading(LOADING)
            pages.items.isEmpty() -> Notice(NO_COMMITS, Modifier.padding(16.dp))
            else -> LazyColumn(Modifier.fillMaxSize(), state = list, contentPadding = bottom) {
                itemsIndexed(pages.items, key = { _, item -> item.key }) { index, item ->
                    val graph = remember(item) { rowGraph(item) }
                    GraphRowView(
                        item, graph, width, colors, pages.upstream?.name,
                        mine = item.commit?.let { pages.origins[it.id]?.session } == session, matched = index == current,
                    ) {
                        val commit = item.commit
                        if (commit != null) {
                            open(CommitPage(commit.id))
                        } else {
                            markerRange(item.row.kind, pages.head, pages.upstream)?.let { (base, revision) ->
                                open(RangePage(markerLabel(item.row.kind, pages.upstream?.name), base, revision))
                            }
                        }
                    }
                }
                item(key = "footer") {
                    when {
                        error != null -> Notice(error, Modifier.padding(16.dp), Tone.Danger) { scope.launch { pages.more() } }
                        pages.loading || pages.next != null -> Loading(LOADING_MORE)
                        else -> Text(
                            if (pages.shallow) SHALLOW else START, Modifier.fillMaxWidth().padding(24.dp),
                            textAlign = TextAlign.Center, style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun GraphRowView(
    item: GraphItem, graph: RowGraph, width: Float, colors: LaneColors, upstream: String?, mine: Boolean,
    matched: Boolean, open: () -> Unit,
) {
    val scheme = MaterialTheme.colorScheme
    val commit = item.commit
    val label = commit?.let {
        listOfNotNull(
            it.summary, *shownRefs(it.refs).map(GitRef::name).toTypedArray(), it.author, relativeTime(it.committed).toString(),
            if (mine) THIS_SESSION else null, if (it.remoteOnly) REMOTE_ONLY else null,
        ).joinToString(", ")
    } ?: markerLabel(item.row.kind, upstream)
    Surface(
        onClick = open, color = if (matched) scheme.secondaryContainer else scheme.surface,
        modifier = Modifier.fillMaxWidth().height(ROW_HEIGHT.dp).semantics(mergeDescendants = true) {
            contentDescription = label
            selected = matched
        },
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Lanes(graph, width, colors)
            if (commit == null) {
                Text(label, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Icon(Icons.AutoMirrored.Rounded.ArrowForward, null, Modifier.padding(end = 16.dp).size(18.dp), tint = scheme.onSurfaceVariant)
                return@Row
            }
            Column(Modifier.weight(1f).padding(end = 16.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    val refs = shownRefs(commit.refs)
                    refs.take(MAX_ROW_REFS).forEach { RefChip(it, colors.of(item.row.color)) }
                    if (refs.size > MAX_ROW_REFS) {
                        Text("+${refs.size - MAX_ROW_REFS}", style = MaterialTheme.typography.labelSmall, color = scheme.onSurfaceVariant)
                    }
                    Text(
                        commit.summary, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.bodyMedium,
                        color = if (commit.remoteOnly) scheme.onSurfaceVariant else scheme.onSurface,
                        maxLines = 1, overflow = TextOverflow.Ellipsis,
                    )
                }
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (mine) {
                        Surface(color = scheme.tertiaryContainer, contentColor = scheme.onTertiaryContainer, shape = RoundedCornerShape(6.dp)) {
                            Text(THIS_SESSION, Modifier.padding(horizontal = 6.dp), style = MaterialTheme.typography.labelSmall)
                        }
                    }
                    Text(
                        "${shortHash(commit.id)} · ${commit.author} · ${relativeTime(commit.committed)}",
                        style = MaterialTheme.typography.bodySmall, color = scheme.onSurfaceVariant, maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}
