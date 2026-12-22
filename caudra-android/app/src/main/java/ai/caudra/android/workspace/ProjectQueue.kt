package ai.caudra.android.workspace

import ai.caudra.android.chat.ChatController
import ai.caudra.android.chat.ChatState
import ai.caudra.android.chat.Markdown
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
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
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

private suspend fun <T> listQueue(read: suspend () -> T) = try {
    Result.success(read())
} catch (cancelled: CancellationException) {
    throw cancelled
} catch (failure: Exception) {
    Result.failure(failure)
}

@Composable
internal fun ProjectQueue(
    route: QueueRoute, api: QueueApi, launches: Launches, back: () -> Unit,
    chat: @Composable (Launch, () -> Unit) -> Unit,
) {
    val place = route.place
    var board by remember { mutableStateOf<Result<QueueBoard>?>(null) }
    var issues by remember { mutableStateOf<Result<List<QueueItem>?>?>(null) }
    var showingIssues by rememberSaveable { mutableStateOf(false) }
    var refresh by remember { mutableIntStateOf(0) }
    var busy by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    val current = route.selected
    if (current != null) {
        chat(current) { route.selected = null; refresh++ }
        return
    }
    val leave = { if (showingIssues) showingIssues = false else back() }
    BackHandler(onBack = leave)
    var loading by remember { mutableStateOf(true) }
    LaunchedEffect(place.key, refresh) {
        loading = true
        failed = false
        launch {
            issues = listQueue { api.issues(place) }
            if (issues?.isSuccess == true && issues?.getOrNull() == null) showingIssues = false
        }
        board = listQueue { api.board(place) }
        loading = false
    }
    fun open(item: QueueItem, fresh: Boolean) {
        if (busy || launches.launched(item)) return
        busy = true
        failed = false
        scope.launch {
            try {
                route.selected = launches.open(item, fresh)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                failed = true
            } finally {
                busy = false
            }
        }
    }
    Surface(Modifier.fillMaxSize()) {
        Column(Modifier.safeDrawingPadding()) {
            Row(Modifier.fillMaxWidth().padding(8.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(leave) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
                Column(Modifier.weight(1f)) {
                    Text(if (showingIssues) "Assigned issues" else "Board", style = MaterialTheme.typography.titleLarge)
                    Text(place.context, style = MaterialTheme.typography.bodySmall, maxLines = 2, overflow = TextOverflow.Ellipsis)
                }
                if (!showingIssues && (issues?.isFailure == true || issues?.getOrNull() != null)) {
                    TextButton({ showingIssues = true; failed = false }, enabled = !busy) { Text("Issues") }
                }
                IconButton({ refresh++ }, enabled = !busy && !loading) { Icon(Icons.Rounded.Refresh, "Refresh") }
            }
            if (busy || loading) LinearProgressIndicator(Modifier.fillMaxWidth())
            if (failed) Text("Couldn’t open this item. Refresh and try again.", Modifier.padding(16.dp), color = MaterialTheme.colorScheme.error)
            val shown = board?.getOrNull()
            when {
                showingIssues -> AssignedIssues(issues, busy, launches) { open(it, false) }
                shown != null -> BoardLanes(route, shown, api, busy || loading, launches::launched, ::open) { board = Result.success(it) }
                board != null -> Text("Couldn’t load the board. Tap Refresh to try again.", Modifier.padding(20.dp), color = MaterialTheme.colorScheme.error)
            }
        }
    }
}

@Composable
private fun AssignedIssues(result: Result<List<QueueItem>?>?, busy: Boolean, launches: Launches, open: (QueueItem) -> Unit) {
    val rows = result?.getOrNull()
    LazyColumn(contentPadding = PaddingValues(20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        when {
            result == null -> item { LinearProgressIndicator(Modifier.fillMaxWidth()) }
            rows == null -> item { Text("Couldn’t load issues. Tap Refresh to try again.", color = MaterialTheme.colorScheme.error) }
            rows.isEmpty() -> item { Text("No open issues assigned to you.") }
            else -> items(rows, key = { it.key }) { row ->
                Card(Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(row.title, style = MaterialTheme.typography.titleMedium, maxLines = 3, overflow = TextOverflow.Ellipsis)
                        if (row.detail.isNotBlank()) Text(row.detail, style = MaterialTheme.typography.bodyMedium)
                        if (launches.launched(row)) Text("Session started. Find it in Workspace.")
                        else TextButton({ open(row) }, enabled = !busy) { Text("Hand to Caudra") }
                    }
                }
            }
        }
    }
}

@Composable
internal fun QueueReview(state: ChatState, controller: ChatController, launch: Launch) {
    val source = state.source ?: return
    val card = source.item.card
    val update = state.changedSource
    val scroll = rememberScrollState()
    LaunchedEffect(update) { if (update != null) scroll.scrollTo(0) }
    Column(Modifier.fillMaxSize().padding(horizontal = 20.dp)) {
        Column(Modifier.weight(1f).verticalScroll(scroll).padding(vertical = 16.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
            Text(if (card) "Start from board card" else "Open issue as a draft", style = MaterialTheme.typography.headlineSmall)
            Destination(state, controller)
            if (update != null) {
                Text(if (card) "Updated card · ${update.item.detail}" else "Updated issue", style = MaterialTheme.typography.titleMedium)
                Text(update.text)
                FlowRow {
                    TextButton({ launch.draft = update.text; controller.acceptChange(update) }) { Text("Use updated text") }
                    if (card && launch.draft != source.text) TextButton({ controller.acceptChange(update) }) { Text("Keep my edits") }
                }
            }
            if (card) {
                OutlinedTextField(launch.draft, { launch.draft = it }, Modifier.fillMaxWidth(), enabled = !state.sending,
                    label = { Text("Message") }, minLines = 4, maxLines = 12)
            } else {
                Text("You can edit this in the chat. Nothing sends until you tap Send.")
                Markdown(source.text)
            }
        }
        Button({ controller.startFromQueue(launch.draft) }, Modifier.fillMaxWidth(),
            enabled = state.canSend && update == null && launch.draft.isNotBlank()) {
            Text(when {
                state.sending -> "Starting…"
                card -> "Start and send"
                else -> "Open chat"
            })
        }
    }
}
