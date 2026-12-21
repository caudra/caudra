package ai.caudra.android.review

import ai.caudra.android.chat.previewText
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.Session
import android.content.ClipData
import android.os.Build
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.calculateEndPadding
import androidx.compose.foundation.layout.calculateStartPadding
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.ArrowForward
import androidx.compose.material.icons.automirrored.rounded.OpenInNew
import androidx.compose.material.icons.rounded.AutoFixHigh
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.PrimaryTabRow
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.material3.Surface
import androidx.compose.material3.Tab
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshots.SnapshotStateList
import androidx.compose.runtime.toMutableStateList
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

private const val TITLE = "Review"
private const val RECEIPT = "Receipt"
private const val HISTORY = "History"
private const val ADDED = "Added to your draft"
private const val OPEN_CHAT = "Open chat"
private const val COPIED = "Hash copied"
private const val FINDING = "Finding the session checkout…"
private const val NO_CHECKOUT = "No Git checkout listed for this session."
private const val READING_CHECKOUT = "Reading checkout…"
private const val READING_PR = "Reading pull request…"
private const val DETACHED = "Detached HEAD"
private const val NO_UPSTREAM = "No upstream"
private const val WORKING = "Read now from the working tree"
private const val CLEAN = "No uncommitted changes."
private const val MORE_UNCOMMITTED = "More uncommitted files omitted."
private const val NO_SESSION_COMMITS = "No commit among the latest 20 was made by this session."
private const val LATEST = "Latest message"
private const val READING_COMMITS = "Reading recent commits…"
private const val COPY_HINT_SDK = 33
private val bottomGap = 24.dp

private val stackSaver = listSaver<SnapshotStateList<Page>, String>(
    save = { stack -> stack.map(Page::encode) },
    restore = { saved -> saved.map(::decodePage).toMutableStateList() },
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ReviewScreen(client: ServerClient, server: Server, session: Session, onBack: () -> Unit, addToDraft: (String) -> Unit) {
    key(client, server.id, session.node, session.id) {
        val api = remember { ReviewApi(client, server, session.node) }
        val stack = rememberSaveable(saver = stackSaver) { mutableStateListOf<Page>() }
        var tab by rememberSaveable { mutableIntStateOf(0) }
        var source by rememberSaveable { mutableStateOf(Source.Auto) }
        var searching by rememberSaveable { mutableStateOf(false) }
        var refresh by remember { mutableIntStateOf(0) }
        val snackbar = remember { SnackbarHostState() }
        val scope = rememberCoroutineScope()
        val clipboard = LocalClipboard.current
        val receiptList = rememberLazyListState()
        val graphList = remember(source, refresh) { LazyListState() }

        val tree = rememberLoad(refresh) { api.worktree(session.id) }
        val worktree = tree.value
        val git = remember(worktree) { worktree?.takeUnless(Worktree::folder)?.let(api::git) }
        val pages = remember(git, source, refresh) { git?.let { GraphPages(it, source) } }
        val top = stack.lastOrNull()

        fun open(page: Page) {
            stack.add(page)
        }

        fun back() {
            if (stack.isEmpty()) onBack() else stack.removeAt(stack.lastIndex)
        }

        fun draft(text: String) {
            addToDraft(text)
            scope.launch {
                snackbar.currentSnackbarData?.dismiss()
                val result = snackbar.showSnackbar(ADDED, OPEN_CHAT, withDismissAction = true, duration = SnackbarDuration.Short)
                if (result == SnackbarResult.ActionPerformed) onBack()
            }
        }

        fun copy(text: String) {
            scope.launch {
                clipboard.setClipEntry(ClipEntry(ClipData.newPlainText(COPIED, text)))
                if (Build.VERSION.SDK_INT < COPY_HINT_SDK) snackbar.showSnackbar(COPIED)
            }
        }

        BackHandler(onBack = ::back)
        Scaffold(
            topBar = {
                TopAppBar(
                    title = { Heading(top, session, worktree) },
                    navigationIcon = { IconButton(onClick = ::back) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") } },
                    actions = {
                        if (top == null && tab == 1 && pages != null) {
                            IconButton(onClick = { searching = !searching }) {
                                Icon(if (searching) Icons.Rounded.Close else Icons.Rounded.Search, if (searching) "Close search" else "Search history")
                            }
                        }
                        IconButton(onClick = { refresh++ }) { Icon(Icons.Rounded.Refresh, "Refresh") }
                    },
                )
            },
            snackbarHost = { SnackbarHost(snackbar) },
        ) { padding ->
            val direction = LocalLayoutDirection.current
            val bottom = PaddingValues(bottom = padding.calculateBottomPadding() + bottomGap)
            Box(
                Modifier.fillMaxSize().padding(
                    top = padding.calculateTopPadding(), start = padding.calculateStartPadding(direction),
                    end = padding.calculateEndPadding(direction),
                ),
            ) {
                Layer(covered = top != null) {
                    Column(Modifier.fillMaxSize()) {
                        PrimaryTabRow(selectedTabIndex = tab) {
                            listOf(RECEIPT, HISTORY).forEachIndexed { index, label ->
                                Tab(selected = tab == index, onClick = { tab = index }, text = { Text(label) })
                            }
                        }
                        when {
                            tree is Load.Loading -> Loading(FINDING)
                            tree is Load.Failed -> Notice(tree.message, Modifier.padding(16.dp), Tone.Danger) { refresh++ }
                            git == null || worktree == null -> Notice(NO_CHECKOUT, Modifier.padding(16.dp))
                            tab == 0 -> Receipt(api, git, worktree, session, refresh, receiptList, bottom, ::open, ::draft)
                            pages != null -> GraphTab(
                                pages, session.id, source, { source = it }, searching, { searching = false }, graphList, bottom, ::open,
                            )
                        }
                    }
                }
                if (git != null) {
                    stack.forEachIndexed { index, page ->
                        key(index, page) {
                            Layer(covered = index < stack.lastIndex) {
                                when (page) {
                                    is CommitPage -> CommitView(git, page, refresh, bottom, ::open, ::copy)
                                    is RangePage -> RangeView(git, page, refresh, bottom, ::open)
                                    is DiffPage -> DiffView(git, page, refresh, bottom, ::draft)
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun Layer(covered: Boolean, content: @Composable () -> Unit) {
    val hidden = if (covered) Modifier.graphicsLayer { alpha = 0f }.clearAndSetSemantics {} else Modifier
    Surface(Modifier.fillMaxSize().then(hidden), content = content)
}

@Composable
private fun Heading(top: Page?, session: Session, tree: Worktree?) {
    val (title, subtitle) = when (top) {
        null -> TITLE to listOfNotNull(session.title, tree?.branch).joinToString(" · ")
        is CommitPage -> shortHash(top.id) to "Commit"
        is RangePage -> top.title to "${shortHash(top.base)}..${shortHash(top.revision)}"
        is DiffPage -> top.query.path.substringAfterLast('/') to top.query.path.substringBeforeLast('/', "")
    }
    Column {
        Text(title, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleLarge)
        if (subtitle.isNotEmpty()) {
            Text(
                subtitle, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun Receipt(
    api: ReviewApi, git: GitApi, tree: Worktree, session: Session, refresh: Int, list: LazyListState,
    bottom: PaddingValues, open: (Page) -> Unit, draft: (String) -> Unit,
) {
    var attempt by remember { mutableIntStateOf(0) }
    val checkout = rememberLoad(git, refresh, attempt) { git.checkout() }
    val commits = rememberLoad(tree, refresh, attempt) { api.sessionCommits(tree, session.id) }
    val local = checkout.value
    val review = rememberLoad(local) {
        local?.let {
            val found = api.review(it)
            if (found.checks.isNullOrEmpty()) return@let found
            val now = git.checkout()
            when {
                !it.same(now) -> found.copy(stale = Notes.MOVED)
                now.status.dirty -> found.copy(stale = Notes.EDITS)
                else -> found
            }
        }
    }
    val retry: () -> Unit = { attempt++ }
    LazyColumn(Modifier.fillMaxSize(), state = list, contentPadding = bottom) {
        if (session.preview.isNotBlank()) {
            item(key = "latest") {
                SectionTitle(LATEST)
                SelectionContainer {
                    Text(previewText(session.preview), Modifier.padding(horizontal = 20.dp), style = MaterialTheme.typography.bodyMedium)
                }
            }
        }
        item(key = "checkout") {
            SectionTitle("Checkout at review")
            Loaded(checkout, READING_CHECKOUT, retry) { found ->
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Fact("Branch", found.branch ?: DETACHED)
                    Fact("Revision", found.head?.let(::shortHash) ?: Notes.NO_REVISION, mono = true)
                    Fact("Upstream", found.upstream?.let { "${it.ahead} ahead, ${it.behind} behind ${it.name}" } ?: NO_UPSTREAM)
                    Fact("Folder", tree.root, mono = true)
                }
            }
        }
        sessionCommits(commits, open, retry)
        local?.let { uncommitted(it, open) }
        item(key = "review") {
            SectionTitle("Pull request")
            when {
                local == null && checkout is Load.Failed -> Notice(checkout.message, Modifier.padding(horizontal = 16.dp), Tone.Danger)
                else -> Loaded(review, READING_PR, retry) { found -> found?.let { PullRequest(it, draft) } }
            }
        }
    }
}

private fun LazyListScope.sessionCommits(state: Load<List<SessionCommit>>, open: (Page) -> Unit, retry: () -> Unit) {
    item(key = "commits") { SectionTitle("Commits from this session") }
    when (state) {
        is Load.Done -> {
            if (state.value.isEmpty()) item(key = "no-commits") { Notice(NO_SESSION_COMMITS, Modifier.padding(horizontal = 16.dp)) }
            items(state.value, key = { "commit:${it.id}" }) { commit ->
                Surface(onClick = { open(CommitPage(commit.id)) }, modifier = Modifier.fillMaxWidth()) {
                    Row(
                        Modifier.heightIn(min = 56.dp).padding(horizontal = 20.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(16.dp),
                    ) {
                        Column(Modifier.weight(1f)) {
                            Text(commit.summary, maxLines = 2, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodyLarge)
                            Text(
                                "${shortHash(commit.id)} · ${relativeTime(commit.time)}", style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        Icon(Icons.AutoMirrored.Rounded.ArrowForward, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
            }
        }
        else -> item(key = "commits-state") { Loaded(state, READING_COMMITS, retry) {} }
    }
}

private fun LazyListScope.uncommitted(local: Checkout, open: (Page) -> Unit) {
    val status = local.status
    item(key = "uncommitted") {
        SectionTitle("Uncommitted files")
        Text(
            if (status.dirty) WORKING else CLEAN, Modifier.padding(horizontal = 20.dp),
            style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
    STATUS_GROUPS.forEach { group ->
        items(status.groups[group].orEmpty(), key = { "$group:${it.path}" }) { entry ->
            val file = ChangedFile(entry.path, entry.from, entry.status, null)
            FileRow(file, group) {
                val target = if (group == "staged") "staged" else "working"
                open(DiffPage(
                    DiffQuery(entry.path, entry.from, target), "${local.head ?: Notes.NO_REVISION}, uncommitted, $group",
                    uncommitted = true, head = local.head, branch = local.branch,
                ))
            }
        }
    }
    if (status.truncated) item(key = "more-uncommitted") { Notice(MORE_UNCOMMITTED, Modifier.padding(16.dp), Tone.Warning) }
}

@Composable
private fun PullRequest(review: Review, draft: (String) -> Unit) {
    val links = LocalUriHandler.current
    val request = review.request
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        if (request != null) {
            Text(
                "#${request.number} ${request.title}", Modifier.padding(horizontal = 20.dp),
                style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold,
            )
            TextButton(onClick = { links.openUri(request.url) }, modifier = Modifier.padding(start = 8.dp)) {
                Icon(Icons.AutoMirrored.Rounded.OpenInNew, null, Modifier.size(18.dp))
                Text("Open pull request", Modifier.padding(start = 8.dp))
            }
            Fact("State", request.state)
            Fact("Review", request.reviewDecision?.let(::words) ?: "Unknown")
            Fact("PR head", shortHash(request.headSha), mono = true)
        }
        review.note?.let { Notice(it, Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) }
        SectionTitle("Checks: ${checksLabel(review)}")
        if (request != null) {
            review.checks.orEmpty().forEach { check ->
                val outcome = words(check.conclusion ?: if (check.status == "completed") "Unknown" else check.status)
                if (check.failed) {
                    Surface(onClick = { draft(checkDraft(check, request.headSha)) }, modifier = Modifier.fillMaxWidth()) {
                        Row(
                            Modifier.heightIn(min = 56.dp).padding(horizontal = 20.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            Column(Modifier.weight(1f)) {
                                Text(check.name, style = MaterialTheme.typography.bodyLarge)
                                Text(outcome, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                            }
                            Icon(Icons.Rounded.AutoFixHigh, null, tint = MaterialTheme.colorScheme.primary)
                            Text("Draft a fix", color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.labelLarge)
                        }
                    }
                } else {
                    Row(Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 6.dp)) {
                        Text(check.name, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
                        Text(outcome, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
            }
        }
    }
}
