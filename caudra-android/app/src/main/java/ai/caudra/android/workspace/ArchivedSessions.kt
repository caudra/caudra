package ai.caudra.android.workspace

import ai.caudra.android.SwipeAction
import ai.caudra.android.SwipeRow
import ai.caudra.android.chat.previewText
import ai.caudra.android.key as sessionKey
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.Session
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Unarchive
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import java.io.IOException
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ArchivedSessions(client: ServerClient, server: Server, onBack: () -> Unit, onChanged: () -> Unit) {
    key(client, server.id) {
        val actions = remember { SessionActions(client, server) }
        val snackbar = remember { SnackbarHostState() }
        val scope = rememberCoroutineScope()
        var rows by remember { mutableStateOf(emptyList<Session>()) }
        var busy by remember { mutableStateOf(false) }
        var refreshing by remember { mutableStateOf(false) }
        var error by remember { mutableStateOf<String?>(null) }

        suspend fun request(failure: String, action: suspend () -> Unit): Boolean {
            if (busy) return false
            snackbar.currentSnackbarData?.dismiss()
            busy = true
            error = null
            try {
                action()
                return true
            } catch (_: IOException) {
                error = failure
                return false
            } finally {
                busy = false
            }
        }

        suspend fun refresh() {
            if (busy) return
            refreshing = true
            request("Could not load archived sessions from ${server.name}.") {
                rows = client.archived(server).distinctBy { it.sessionKey }
            }
            refreshing = false
        }

        suspend fun restore(session: Session) {
            val before = rows
            rows = before - session
            val restored = request("Could not restore this session.") {
                actions.archive(session, false)
                onChanged()
            }
            if (!restored) {
                rows = before
                return
            }
            val result = snackbar.showSnackbar("Session restored", "Undo", withDismissAction = true, duration = SnackbarDuration.Long)
            if (result == SnackbarResult.ActionPerformed) {
                request("Could not archive this session again.") {
                    actions.archive(session, true)
                    rows = before
                    onChanged()
                }
            }
        }

        LaunchedEffect(Unit) { refresh() }
        Scaffold(
            modifier = Modifier.imePadding(),
            topBar = {
                TopAppBar(
                    title = { Text("Archived sessions", maxLines = 1, overflow = TextOverflow.Ellipsis) },
                    navigationIcon = { IconButton(onBack) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") } },
                    actions = {
                        IconButton({ scope.launch { refresh() } }, enabled = !busy) { Icon(Icons.Rounded.Refresh, "Refresh") }
                    },
                )
            },
            snackbarHost = { SnackbarHost(snackbar) },
        ) { padding ->
            Column(Modifier.fillMaxSize().padding(padding), horizontalAlignment = Alignment.CenterHorizontally) {
                if (busy && !refreshing) LinearProgressIndicator(Modifier.fillMaxWidth())
                error?.let {
                    Text(it, Modifier.padding(16.dp).semantics { liveRegion = LiveRegionMode.Polite }, color = MaterialTheme.colorScheme.error)
                }
                PullToRefreshBox(refreshing, { scope.launch { refresh() } }, Modifier.fillMaxSize(), contentAlignment = Alignment.TopCenter) {
                    ArchiveList(rows, busy, showEmpty = error == null && !busy) { scope.launch { restore(it) } }
                }
            }
        }
    }
}

@Composable
private fun ArchiveList(rows: List<Session>, busy: Boolean, showEmpty: Boolean, restore: (Session) -> Unit) {
    var query by rememberSaveable { mutableStateOf("") }
    val visible = remember(rows, query) {
        val term = query.trim()
        if (term.isEmpty()) rows else rows.filter { session ->
            listOf(session.title, session.machine, session.cwd, session.preview).any { it.contains(term, ignoreCase = true) }
        }
    }
    LazyColumn(Modifier.widthIn(max = 780.dp).fillMaxSize(), contentPadding = PaddingValues(vertical = 12.dp)) {
        if (rows.isNotEmpty()) item("search") {
            OutlinedTextField(
                query, { query = it }, Modifier.fillMaxWidth().padding(horizontal = 16.dp), singleLine = true,
                label = { Text("Search archived sessions") }, leadingIcon = { Icon(Icons.Rounded.Search, null) },
                trailingIcon = { if (query.isNotEmpty()) IconButton({ query = "" }) { Icon(Icons.Rounded.Close, "Clear search") } },
            )
        }
        if (visible.isEmpty() && showEmpty) item("empty") {
            Text(if (rows.isEmpty()) "No archived sessions." else "No matching sessions.", Modifier.padding(16.dp))
        }
        items(visible, key = { it.sessionKey }) { session ->
            val title = previewText(session.title)
            val action = if (busy) null else SwipeAction("Restore", Icons.Rounded.Unarchive) { restore(session) }
            SwipeRow(action, action, Modifier.animateItem()) { ListItem(
                headlineContent = { Text(title, maxLines = 3, overflow = TextOverflow.Ellipsis) },
                supportingContent = {
                    val location = listOf(session.machine, session.cwd).filter(String::isNotBlank).joinToString(" · ")
                    Text(location, maxLines = 2, overflow = TextOverflow.Ellipsis)
                },
                trailingContent = {
                    TextButton({ restore(session) }, Modifier.semantics { contentDescription = "Restore ${title.text}" }, enabled = !busy) {
                        Text("Restore")
                    }
                },
            ) }
        }
    }
}
