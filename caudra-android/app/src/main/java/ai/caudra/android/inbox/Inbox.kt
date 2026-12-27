package ai.caudra.android.inbox

import ai.caudra.android.chat.previewText
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerError
import android.text.format.DateUtils
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.currentStateAsState
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

@Composable
internal fun Inbox(client: ServerClient, server: Server, open: (Approval) -> Boolean, openSpaces: () -> Unit, onBack: () -> Unit) {
    Surface(Modifier.fillMaxSize()) {
        key(server.id, client) {
            val api = remember { InboxApi(client, server) }
            var queue by rememberSaveable { mutableStateOf(Queue.Inbox) }
            Column(Modifier.fillMaxSize().safeDrawingPadding()) {
                key(queue) { Listing(api, server.name, queue, { queue = it }, open, openSpaces, onBack) }
            }
        }
    }
}

@Composable
private fun Header(title: String, server: String, back: () -> Unit, refresh: (() -> Unit)? = null) {
    Row(Modifier.fillMaxWidth().padding(8.dp), verticalAlignment = Alignment.CenterVertically) {
        IconButton(onClick = back) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
        Column(Modifier.weight(1f).padding(horizontal = 8.dp)) {
            Text(title, style = MaterialTheme.typography.headlineSmall)
            Text(server, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        if (refresh != null) IconButton(onClick = refresh) { Icon(Icons.Rounded.Refresh, "Refresh") }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Listing(
    api: InboxApi, server: String, queue: Queue, switch: (Queue) -> Unit, open: (Approval) -> Boolean, openSpaces: () -> Unit, back: () -> Unit,
) {
    val lifecycle by LocalLifecycleOwner.current.lifecycle.currentStateAsState()
    val scope = rememberCoroutineScope()
    val scroll = rememberLazyListState()
    var page by remember { mutableStateOf<Page?>(null) }
    var selected by remember { mutableStateOf<Entry?>(null) }
    var refresh by remember { mutableIntStateOf(0) }
    var more by remember { mutableStateOf(false) }
    var loading by remember { mutableStateOf(true) }
    var failure by remember { mutableStateOf<String?>(null) }
    var notice by remember { mutableStateOf<String?>(null) }

    fun reload(append: Boolean = false) {
        more = append
        loading = true
        refresh++
    }

    LaunchedEffect(refresh, lifecycle) {
        if (lifecycle != Lifecycle.State.RESUMED) return@LaunchedEffect
        loading = true
        failure = null
        val previous = page.takeIf { more }
        try {
            page = withContext(Dispatchers.Default) { api.list(queue, previous) }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (error: Exception) {
            page = previous
            failure = error.failure(listing = true)
        } finally {
            more = false
            loading = false
        }
    }
    val entry = selected
    if (entry != null) {
        Details(api, server, entry, close = { selected = null }, refresh = { result ->
            selected = null
            notice = result
            page = null
            reload()
        })
        return
    }

    fun refreshList() {
        if (loading) return
        notice = null
        reload()
    }

    fun putOff(budget: SpentBudget) {
        notice = null
        loading = true
        scope.launch {
            notice = try {
                withContext(Dispatchers.Default) { api.putOff(budget) }
                "The work waits until the budget starts over."
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (error: Exception) {
                error.decisionFailure()
            }
            reload()
        }
    }

    BackHandler(onBack = back)
    Header("Inbox", server, back, ::refreshList)
    Row(Modifier.padding(horizontal = 20.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        for (choice in Queue.entries) {
            FilterChip(queue == choice, onClick = { switch(choice) }, label = { Text(choice.title) })
        }
    }
    notice?.let { Notice(it) }
    failure?.let { Notice(it, failed = true, retry = { reload(page != null) }) }
    val current = page
    if (loading && current == null) Loading()
    if (current == null) return
    if (loading && more) LinearProgressIndicator(Modifier.fillMaxWidth())
    if (current.paused) Notice("Message delivery is paused on this server.")
    val groups = remember(current) { current.entries.groupBy { it.kind } }
    PullToRefreshBox(loading && !more, ::refreshList, Modifier.fillMaxSize()) {
        LazyColumn(Modifier.fillMaxSize(), scroll, contentPadding = PaddingValues(bottom = 24.dp)) {
            if (groups.isEmpty()) item {
                Notice(if (queue == Queue.Inbox) "Nothing needs your attention." else "No commissions yet.")
            }
            for (kind in Kind.entries) {
                val rows = groups[kind] ?: continue
                val extra = current.more[kind] ?: 0
                item {
                    val count = if (extra > 0) "${rows.size} of ${rows.size + extra}" else rows.size.toString()
                    Text("${kind.title} · $count", Modifier.padding(start = 20.dp, top = 20.dp, bottom = 4.dp),
                        style = MaterialTheme.typography.titleSmall, color = MaterialTheme.colorScheme.primary)
                }
                items(rows) { row ->
                    InboxRow(row, enabled = !loading, ::putOff) {
                        notice = null
                        if (row.kind == Kind.BUDGET) openSpaces()
                        else if (row.kind != Kind.APPROVAL) selected = row
                        else if (row.approval == null || !open(row.approval)) {
                            notice = "This request changed or is no longer available."
                            reload()
                        }
                    }
                }
            }
            if (current.next != null) item {
                OutlinedButton(onClick = { reload(append = true) }, enabled = !loading,
                    modifier = Modifier.fillMaxWidth().padding(20.dp)) { Text("Show more") }
            }
        }
    }
}

@Composable
private fun InboxRow(entry: Entry, enabled: Boolean, putOff: (SpentBudget) -> Unit, open: () -> Unit) {
    val spent = entry.kind == Kind.BUDGET
    val label = if (spent) "Open spaces" else if (entry.approval != null) "Open session" else null
    Row(Modifier.fillMaxWidth().clickable(enabled = enabled, onClick = open, onClickLabel = label).padding(horizontal = 20.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Text(entry.title, style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
            entry.subtitle?.let { Text(it, style = MaterialTheme.typography.bodyMedium, maxLines = 2, overflow = TextOverflow.Ellipsis) }
            entry.preview?.let { Text(previewText(it), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = if (spent) Int.MAX_VALUE else 2, overflow = TextOverflow.Ellipsis) }
            entry.created?.let { Text(DateUtils.getRelativeTimeSpanString(it).toString(), style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant) }
            entry.budget?.let { OutlinedButton(onClick = { putOff(it) }, enabled = enabled) { Text(it.later) } }
        }
        if (label != null) Text(label, Modifier.weight(0.65f, fill = false).padding(start = 8.dp),
            color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.labelLarge)
        else Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
    }
    HorizontalDivider(Modifier.padding(horizontal = 20.dp), color = MaterialTheme.colorScheme.outlineVariant)
}

private fun Exception.decisionFailure() =
    if (this is ServerError) failure() else "Could not confirm the decision. Check the inbox before trying again."

@Composable
private fun Details(api: InboxApi, server: String, entry: Entry, close: () -> Unit, refresh: (String?) -> Unit) {
    val scope = rememberCoroutineScope()
    var review by remember { mutableStateOf<Review?>(null) }
    var failure by remember { mutableStateOf<String?>(null) }
    var sending by remember { mutableStateOf(false) }
    var asking by remember { mutableStateOf<Action?>(null) }
    val back = { if (!sending) { if (failure == null) close() else refresh(null) } }
    BackHandler(onBack = back)
    Header(when (entry.kind) {
        Kind.HELD -> "Review message"
        Kind.WORK_REVIEW -> "Paused work"
        Kind.COMMISSION, Kind.COMMISSION_FAILED, Kind.HISTORY -> "Commission"
        else -> entry.kind.title
    }, server, back)
    LaunchedEffect(entry) {
        try {
            review = withContext(Dispatchers.Default) { api.open(entry) }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (error: Exception) {
            failure = error.failure()
        }
    }
    failure?.let {
        Notice(it, failed = true)
        TextButton(onClick = back, modifier = Modifier.padding(horizontal = 12.dp)) { Text("Back to inbox") }
        return
    }
    val current = review ?: return Loading()
    if (sending) LinearProgressIndicator(Modifier.fillMaxWidth())
    LazyColumn(contentPadding = PaddingValues(20.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
        item { Text(current.title, style = MaterialTheme.typography.titleLarge) }
        items(current.facts) { fact ->
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(fact.label, style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.primary)
                SelectionContainer { Text(fact.value) }
            }
        }
        current.warning?.let { item { Text(it, color = MaterialTheme.colorScheme.error) } }
        if (current.actions.isNotEmpty()) item {
            HorizontalDivider()
            Column(Modifier.padding(top = 12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                for (action in current.actions) {
                    val choose = { asking = action }
                    if (action == Action.Release || action == Action.Approve || action == Action.Retry) {
                        Button(choose, Modifier.fillMaxWidth(), enabled = !sending) { Text(action.label) }
                    } else {
                        OutlinedButton(choose, Modifier.fillMaxWidth(), enabled = !sending) { Text(action.label) }
                    }
                }
            }
        }
    }
    asking?.let { action ->
        Confirmation(action, dismiss = { asking = null }) { input, interrupt ->
            if (!sending && asking == action) {
                sending = true
                asking = null
                scope.launch {
                    try {
                        refresh(withContext(Dispatchers.Default) { api.decide(current, action, input, interrupt) })
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (error: Exception) {
                        review = null
                        failure = error.decisionFailure()
                    } finally {
                        sending = false
                    }
                }
            }
        }
    }
}

@Composable
private fun Confirmation(action: Action, dismiss: () -> Unit, confirm: (String, Boolean) -> Unit) {
    var input by remember { mutableStateOf("") }
    var interrupt by remember { mutableStateOf(false) }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text(action.prompt) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                action.input?.let { label ->
                    OutlinedTextField(input, { input = it }, label = { Text(label) }, minLines = 2, maxLines = 6)
                }
                if (action == Action.Guide) Row(verticalAlignment = Alignment.CenterVertically) {
                    Checkbox(interrupt, onCheckedChange = { interrupt = it })
                    Text("Interrupt the current step")
                }
            }
        },
        dismissButton = { TextButton(onClick = dismiss) { Text("Go back") } },
        confirmButton = {
            Button(onClick = { confirm(input, interrupt) }, enabled = action.input == null || input.isNotBlank()) { Text(action.label) }
        },
    )
}

@Composable
private fun Notice(text: String, failed: Boolean = false, retry: (() -> Unit)? = null) {
    Column(Modifier.padding(horizontal = 20.dp, vertical = 12.dp)) {
        Text(text, color = if (failed) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant)
        if (retry != null) TextButton(onClick = retry) { Text("Try again") }
    }
}

@Composable
private fun Loading() {
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
}
