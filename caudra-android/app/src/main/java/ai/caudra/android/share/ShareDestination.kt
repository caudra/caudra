package ai.caudra.android.share

import ai.caudra.android.HubModel
import ai.caudra.android.HubState
import ai.caudra.android.chat.AttachmentException
import ai.caudra.android.chat.Draft
import ai.caudra.android.chat.NEW_DRAFT
import ai.caudra.android.chat.previewText
import ai.caudra.android.files.FilesApi
import ai.caudra.android.files.Kind
import ai.caudra.android.files.ROOT
import ai.caudra.android.files.parentOf
import ai.caudra.android.files.workbenchId
import ai.caudra.android.key
import ai.caudra.android.HubAvatar
import ai.caudra.android.label
import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import ai.caudra.android.otherSessions
import ai.caudra.android.workspace.Catalog
import ai.caudra.android.workspace.Place
import ai.caudra.android.workspace.catalog
import android.text.format.Formatter
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException

private const val DIRECT_UNAVAILABLE = "This chat isn’t available. Choose where to add what you shared."

internal enum class Step(val title: String) {
    Choose("Share to Caudra"), Hub("Choose a hub"), Chat("Add to chat"), Project("Choose a project"),
    Folder("Choose a folder"), Confirm("Review upload"),
}

internal class SharePicker {
    var step by mutableStateOf(Step.Choose)
    var place by mutableStateOf<Place?>(null)
    var folder by mutableStateOf(ROOT)
    var names by mutableStateOf<List<String>?>(null)
    var offerChat by mutableStateOf(false)
}

@Composable
internal fun ShareDestination(model: HubModel, state: HubState, server: Server, share: ShareState,
    open: (Session?, Place?) -> Unit, refresh: () -> Unit) {
    val upload = share as? ShareState.Uploading
    val picker = model.shares.picker
    var step by picker::step
    var place by picker::place
    var folder by picker::folder
    var stop by remember { mutableStateOf(false) }
    LaunchedEffect(upload) {
        if (upload != null && !upload.running && upload.error == null && picker.offerChat) {
            picker.offerChat = false
            step = Step.Chat
        }
        if (upload != null && upload.completed > 0) refresh()
    }
    fun back() {
        when (step) {
            Step.Choose -> if (upload?.running == true) stop = true else model.shares.close()
            Step.Folder -> if (folder == ROOT) step = Step.Project else folder = parentOf(folder)
            Step.Confirm -> step = Step.Folder
            else -> step = Step.Choose
        }
    }
    BackHandler { back() }
    val ready = share as? ShareState.Ready
    val direct = ready?.let(state::directShare)
    val context = LocalContext.current
    LaunchedEffect(direct) {
        fun chooseInstead(problem: String) {
            model.shares.chooseDestination()
            Toast.makeText(context, problem, Toast.LENGTH_LONG).show()
        }
        when (direct) {
            is DirectShare.Chat -> {
                val problem = addShare(model, server, requireNotNull(ready?.draft), direct.session, null)
                if (problem == null) open(direct.session, null) else chooseInstead(problem)
            }
            DirectShare.Unavailable -> chooseInstead(ready?.reason ?: DIRECT_UNAVAILABLE)
            else -> Unit
        }
    }
    if (stop && upload?.running == true) AlertDialog(onDismissRequest = { stop = false },
        title = { Text("Stop uploading?") }, text = { Text("Files already uploaded will stay in the folder. Check it before trying again.") },
        confirmButton = { TextButton({ model.shares.close(); refresh() }) { Text("Stop upload") } },
        dismissButton = { TextButton({ stop = false }) { Text("Keep uploading") } })
    Surface(Modifier.fillMaxSize()) {
        Column(Modifier.safeDrawingPadding().imePadding(), horizontalAlignment = Alignment.CenterHorizontally) {
            Column(Modifier.widthIn(max = 680.dp).fillMaxSize().padding(horizontal = 16.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    IconButton(::back) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
                    Text(step.title, style = MaterialTheme.typography.headlineSmall)
                }
                if (step != Step.Hub) {
                    val switch = step == Step.Choose && share is ShareState.Ready && state.servers.size > 1
                    Hub(model, state, server, if (switch) ({ step = Step.Hub }) else null)
                }
                key(step) {
                    when {
                        share is ShareState.Failure -> {
                            Text(share.message)
                            Button(::back) { Text("Close") }
                        }
                        share is ShareState.Reading || ready?.target != null -> {
                            LinearProgressIndicator(Modifier.fillMaxWidth())
                            Text("Reading shared content…")
                            TextButton(::back) { Text("Cancel") }
                        }
                        step == Step.Chat -> {
                            val draft = upload?.references() ?: requireNotNull((share as ShareState.Ready).draft)
                            if (upload == null) Chats(model, state, server, draft, null, state.sessions.orEmpty(), open)
                            else Projects(model, server) { catalog ->
                                if (catalog.places.none { it.key == upload.place.key }) Text("This checkout is no longer available.")
                                else Chats(model, state, server, draft, upload.place, state.sessions.orEmpty().filter {
                                    catalog.forSession(it)?.key == upload.place.key
                                }, open)
                            }
                        }
                        upload != null -> {
                            Progress(upload, ::back, model.shares::chooseAgain) { step = Step.Chat }
                        }
                        step == Step.Hub -> LazyColumn {
                            items(state.servers, key = Server::id) { item ->
                                Hub(model, state, item) {
                                    if (item != server) model.select(item) else back()
                                }
                            }
                        }
                        share is ShareState.Ready -> when (step) {
                            Step.Choose -> Choices(share, state.offline, model::refresh) { action ->
                                picker.offerChat = action == Step.Chat && share.draft == null
                                step = if (picker.offerChat) Step.Project else action
                            }
                            Step.Project -> Projects(model, server) { catalog ->
                                var query by remember { mutableStateOf("") }
                                Search(query, "Search projects and worktrees") { query = it }
                                val matches = catalog.places.filter { it.workbenchId() != null && it.matches(query) }
                                LazyColumn {
                                    if (catalog.incomplete) item { Text("Some linked nodes are unreachable.") }
                                    if (matches.isEmpty()) item { Text("No matching projects.") }
                                    items(matches) { row ->
                                        ListItem({ Text(row.context) }, Modifier.clickable { place = row; folder = ROOT; step = Step.Folder },
                                            supportingContent = { Text(row.root) })
                                    }
                                }
                            }
                            Step.Folder -> place?.let { row ->
                                key(folder) {
                                    Load("Couldn’t open this folder.", { FilesApi(model.client, server, row).list(folder) }) { listing ->
                                        LazyColumn {
                                            item {
                                                Text(row.context, style = MaterialTheme.typography.titleMedium)
                                                Text(location(row, folder))
                                                Button({ step = Step.Confirm }, Modifier.fillMaxWidth()) { Text("Choose this folder") }
                                            }
                                            if (folder != ROOT) item { TextButton(::back) { Text("Parent folder") } }
                                            if (listing.truncated) item { Text("Only part of this folder is shown.") }
                                            items(listing.entries.filter { it.kind == Kind.Directory && !it.symlink }) { entry ->
                                                ListItem({ Text(entry.name) }, Modifier.clickable { folder = entry.path },
                                                    leadingContent = { Icon(Icons.Rounded.Folder, null) })
                                            }
                                        }
                                    }
                                }
                            }
                            Step.Confirm -> place?.let { row ->
                                Confirm(share.batch, picker, row, folder) { names ->
                                    if (model.state.value.active == server) model.shares.upload(model.client, server, row, folder, names)
                                }
                            }
                            else -> Unit
                        }
                    }
                }
            }
        }
    }
}

private fun location(place: Place, folder: String) = if (folder == ROOT) place.root else "${place.root.trimEnd('/')}/$folder"

@Composable
private fun Hub(model: HubModel, state: HubState, server: Server, choose: (() -> Unit)?) {
    val profile = model.profiles.display(server)
    ListItem({ Text(profile.label(state.servers.map(model.profiles::display))) }, if (choose == null) Modifier else Modifier.clickable(onClick = choose),
        leadingContent = { HubAvatar(profile.name, model.profiles.color(server)) },
        supportingContent = { Text(model.client.lastOrigin(server).orEmpty()) },
        trailingContent = { if (choose != null && state.active == server) Text("Change", color = MaterialTheme.colorScheme.primary) })
}

@Composable
private fun Choices(ready: ShareState.Ready, offline: Boolean, retry: () -> Unit, choose: (Step) -> Unit) {
    val batch = ready.batch
    val context = LocalContext.current
    LazyColumn(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        if (batch.text.isNotBlank()) item { Text(batch.text.take(500), maxLines = 4, overflow = TextOverflow.Ellipsis) }
        if (batch.files.isNotEmpty()) item {
            val count = batch.files.size
            val size = Formatter.formatFileSize(context, batch.files.sumOf { it.size })
            Text(if (count == 1) "${batch.files.first().name} · $size" else "$count files · $size", style = MaterialTheme.typography.titleMedium)
        }
        if (offline) item {
            Text("Reconnect to choose a destination.")
            OutlinedButton(retry) { Text("Reconnect") }
        }
        item {
            if (ready.draft != null || batch.files.isNotEmpty()) Button({ choose(Step.Chat) }, Modifier.fillMaxWidth(), enabled = !offline) {
                Text(if (ready.draft == null) "Upload and add paths to chat" else "Add to chat")
            }
            Text(ready.reason?.let { if (batch.files.isEmpty()) it else "$it Upload to a project, then add the paths to a chat." } ?: "Adds to a draft. Nothing is sent until you tap Send.",
                Modifier.padding(vertical = 6.dp), style = MaterialTheme.typography.bodyMedium)
        }
        if (batch.files.isNotEmpty()) item {
            OutlinedButton({ choose(Step.Project) }, Modifier.fillMaxWidth(), enabled = !offline) { Text("Upload to project") }
        }
        if (batch.files.size > 1) items(batch.files) { Text("${it.name} · ${Formatter.formatFileSize(context, it.size)}") }
    }
}

private fun addShare(model: HubModel, server: Server, draft: Draft, row: Session?, place: Place?): String? {
    val current = model.state.value
    if (!model.shares.active || current.active != server || current.offline ||
        (row != null && current.sessions.orEmpty().none { it.key == row.key })) {
        return "This chat isn’t available. Check the connection and try again."
    }
    val key = row?.key ?: (NEW_DRAFT + place?.key.orEmpty())
    val drafts = model.drafts(server).messages
    try {
        drafts[key] = mergeShare(drafts[key] ?: Draft(), draft)
    } catch (failure: AttachmentException) {
        return failure.message
    }
    model.shares.close()
    return null
}

@Composable
private fun Chats(model: HubModel, state: HubState, server: Server, draft: Draft, place: Place?, sessions: List<Session>, open: (Session?, Place?) -> Unit) {
    var query by remember { mutableStateOf("") }
    var error by remember { mutableStateOf<String?>(null) }
    fun add(row: Session?) {
        error = addShare(model, server, draft, row, place)
        if (error == null) open(row, place.takeIf { row == null })
    }
    Search(query, "Search chats") { query = it }
    if (place != null) Text("Uploaded to ${place.context}. Choose a draft for the paths.")
    error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
    val matches = remember(sessions, query, state.last) { otherSessions(sessions, "", query).sortedByDescending { it.key == state.last } }
    LazyColumn {
        item { Button({ add(null) }, Modifier.fillMaxWidth()) { Text(place?.let { "New session in ${it.context}" } ?: "New session") } }
        if (state.sessions == null) item { LinearProgressIndicator(Modifier.fillMaxWidth()) }
        else if (matches.isEmpty()) item { Text("No matching chats.") }
        items(matches, key = Session::key) { row ->
            ListItem({ Text(previewText(row.title.ifBlank { "Untitled session" })) }, Modifier.clickable { add(row) },
                overlineContent = { Text(listOf(row.machine, row.project, row.id.takeLast(6)).filter(String::isNotBlank).joinToString(" · ")) },
                supportingContent = { Text(previewText(row.preview), maxLines = 2, overflow = TextOverflow.Ellipsis) })
        }
    }
}

@Composable
private fun Confirm(batch: SharedBatch, picker: SharePicker, place: Place, folder: String, upload: (List<String>) -> Unit) {
    val names = picker.names ?: batch.files.map { it.name }
    val valid = runCatching { uploadPaths(folder, names) }.isSuccess
    LazyColumn(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        item {
            Text(place.context, style = MaterialTheme.typography.titleMedium)
            Text(location(place, folder))
            Text("Existing files won’t be replaced.")
            if (picker.offerChat) Text("After upload, choose a chat in this checkout. Nothing will be sent automatically.")
        }
        itemsIndexed(names) { index, name ->
            OutlinedTextField(name, { next -> picker.names = names.toMutableList().apply { set(index, next) } }, Modifier.fillMaxWidth(),
                singleLine = true, label = { Text("File name ${index + 1}") }, isError = !safeFileName(name))
        }
        if (!valid) item { Text("Use a different, valid name for each file.", color = MaterialTheme.colorScheme.error) }
        item { Button({ upload(names) }, Modifier.fillMaxWidth(), enabled = valid) { Text("Upload here") } }
    }
}

@Composable
private fun Progress(upload: ShareState.Uploading, close: () -> Unit, again: () -> Unit, chat: () -> Unit) {
    LazyColumn(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        item {
            Text(upload.place.context, style = MaterialTheme.typography.titleMedium)
            Text(upload.place.root)
            Text("${upload.completed} of ${upload.paths.size} uploaded")
            if (upload.running) LinearProgressIndicator(Modifier.fillMaxWidth())
        }
        upload.error?.let { error -> item { Text(error, color = MaterialTheme.colorScheme.error) } }
        if (!upload.running) item {
            if (upload.completed > 0) Button(chat) { Text("Add uploaded paths to chat") }
            else OutlinedButton(again) { Text("Choose again") }
        }
        item { TextButton(close) { Text(if (upload.running) "Stop upload" else "Done") } }
        itemsIndexed(upload.paths) { index, path -> Text(if (index < upload.completed) "Uploaded: $path" else path) }
    }
}

@Composable
private fun Search(query: String, label: String, change: (String) -> Unit) {
    OutlinedTextField(query, change, Modifier.fillMaxWidth(), singleLine = true, label = { Text(label) })
}

@Composable
private fun Projects(model: HubModel, server: Server, content: @Composable (Catalog) -> Unit) {
    Load("Couldn’t load projects.", { catalog(server.name) { model.client.request(server, "GET", it) } }, content)
}

@Composable
private fun <T : Any> Load(message: String, load: suspend () -> T, content: @Composable (T) -> Unit) {
    var retry by remember { mutableIntStateOf(0) }
    var failed by remember(retry) { mutableStateOf(false) }
    var result by remember(retry) { mutableStateOf<T?>(null) }
    LaunchedEffect(retry) {
        try {
            result = load()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            failed = true
        }
    }
    val value = result
    when {
        value != null -> content(value)
        failed -> {
            Text(message)
            TextButton({ retry++ }) { Text("Try again") }
        }
        else -> LinearProgressIndicator(Modifier.fillMaxWidth())
    }
}
