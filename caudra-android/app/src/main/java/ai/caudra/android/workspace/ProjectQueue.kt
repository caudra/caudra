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
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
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
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

private suspend fun listQueue(read: suspend () -> List<QueueItem>?) = try {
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
    var cards by remember { mutableStateOf<Result<List<QueueItem>?>?>(null) }
    var issues by remember { mutableStateOf<Result<List<QueueItem>?>?>(null) }
    var refresh by remember { mutableIntStateOf(0) }
    var busy by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    val list = rememberLazyListState()
    val scope = rememberCoroutineScope()
    val current = route.selected
    if (current != null) {
        chat(current) { route.selected = null; refresh++ }
        return
    }
    BackHandler(onBack = back)
    LaunchedEffect(place.key, refresh) {
        cards = null
        issues = null
        failed = false
        launch { cards = listQueue { api.cards(place) } }
        launch { issues = listQueue { api.issues(place) } }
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
                IconButton(back) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
                Column(Modifier.weight(1f)) {
                    Text("Project queue", style = MaterialTheme.typography.titleLarge)
                    Text(place.context, style = MaterialTheme.typography.bodySmall)
                }
                IconButton({ refresh++ }, enabled = !busy) { Icon(Icons.Rounded.Refresh, "Refresh") }
            }
            if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
            if (failed) Text("Couldn’t open this item. Refresh the queue and try again.", Modifier.padding(16.dp), color = MaterialTheme.colorScheme.error)
            LazyColumn(state = list, contentPadding = PaddingValues(20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                section("Board", cards, "No open cards.", busy, launches, ::open)
                section("Assigned issues", issues, "No open issues assigned to you.", busy, launches, ::open)
            }
        }
    }
}

private fun LazyListScope.section(
    title: String, result: Result<List<QueueItem>?>?, empty: String, busy: Boolean, launches: Launches,
    open: (QueueItem, Boolean) -> Unit,
) {
    val rows = result?.getOrNull()
    if (result?.isSuccess == true && rows == null) return
    item { Text(title, style = MaterialTheme.typography.titleMedium) }
    when {
        result == null -> item { LinearProgressIndicator(Modifier.fillMaxWidth()) }
        rows == null -> item { Text("Couldn’t load this list. Tap Refresh to try again.", color = MaterialTheme.colorScheme.error) }
        rows.isEmpty() -> item { Text(empty, color = MaterialTheme.colorScheme.onSurfaceVariant) }
        else -> items(rows, key = { "$title:${it.key}" }) { row ->
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(row.title, style = MaterialTheme.typography.titleMedium, maxLines = 3, overflow = TextOverflow.Ellipsis)
                    if (row.detail.isNotBlank()) Text(row.detail, style = MaterialTheme.typography.bodyMedium)
                    if (launches.launched(row)) Text("Session started. Find it in Workspace.")
                    else FlowRow {
                        TextButton({ open(row, false) }, enabled = !busy) { Text(if (row.card) "Start session" else "Hand to Caudra") }
                        if (row.card) TextButton({ open(row, true) }, enabled = !busy) { Text("Start in new worktree") }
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
