package ai.caudra.android.files

import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.review.Load
import ai.caudra.android.review.Loaded
import ai.caudra.android.review.Loading
import ai.caudra.android.review.Notice
import ai.caudra.android.review.Tone
import ai.caudra.android.workspace.Place
import android.content.ClipData
import android.os.Build
import android.text.format.Formatter
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Block
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material.icons.rounded.Link
import androidx.compose.material.icons.rounded.MoreVert
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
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
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.ViewModelStoreOwner
import kotlinx.coroutines.launch
import org.json.JSONArray

private const val BACK = "Back"
private const val CLOSE = "Close file"
private const val REFRESH = "Refresh"
private const val MORE = "More actions"
private const val READING = "Reading files…"
private const val OPENING = "Opening file…"
private const val EMPTY = "This folder is empty."
private const val UNAVAILABLE = "This place has no project files to browse."
private const val TRUNCATED = "This folder has more entries than the server lists. Only the first ones are shown."
private const val FOLDER = "Folder"
private const val LINK = "Link"
private const val IGNORED = "Ignored"
private const val CANNOT_OPEN = "Cannot open"
private const val TOO_LARGE_HERE = "Too large to edit here"
private const val SAVE = "Save"
private const val SAVING = "Saving…"
private const val EDITED = "Edited"
private const val DISCARD = "Discard"
private const val KEEP_EDITING = "Keep editing"
private const val RELOAD = "Reload from server"
private const val DISCARD_CHANGES = "Discard changes"
private const val COPY = "Copy text"
private const val COPY_MINE = "Copy my version"
private const val COPIED = "Copied"
private const val DISMISS = "Dismiss"
private const val TRY_SAVE = "Try again"
private const val UNSAVED_TITLE = "Save your changes?"
private const val DISCARD_TITLE = "Discard your changes?"
private const val CONFLICT = "This file changed on the server after you opened it, so Caudra did not save. " +
    "Copy your version if you need it, then reload."
private const val COPY_HINT_SDK = 33
private const val DIMMED = 0.6f
private val gutter = 16.dp

@Composable
internal fun ProjectFiles(client: ServerClient, server: Server, place: Place, back: () -> Unit) {
    key(client, server.id, place.key) {
        val files = rememberFiles(JSONArray(listOf(server.id, place.key)).toString()) {
            ProjectFilesState(FilesApi(client, server, place))
        }
        LaunchedEffect(files) { files.start() }
        when (val open = files.file) {
            null -> Browser(files, place, back)
            else -> Editor(files, open)
        }
    }
}

@Composable
private fun rememberFiles(retained: String, create: () -> ProjectFilesState): ProjectFilesState {
    val activity = LocalActivity.current
    val retainer = remember(activity) {
        (activity as? ViewModelStoreOwner)?.let { ViewModelProvider(it, FilesRetainer.factory)[FilesRetainer::class.java] }
    }
    val files = remember(retainer, retained) { retainer?.hold(retained, create) ?: create() }
    DisposableEffect(files) {
        onDispose {
            if (activity?.isChangingConfigurations != true) {
                if (retainer == null) files.dispose() else retainer.release(retained)
            }
        }
    }
    return files
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Browser(files: ProjectFilesState, place: Place, back: () -> Unit) {
    val directory = files.directory
    val leave = { if (!files.up()) back() }
    BackHandler(onBack = leave)
    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(place.title, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        if (place.machine.isNotBlank()) Text(
                            place.machine, maxLines = 1, overflow = TextOverflow.Ellipsis,
                            style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                },
                navigationIcon = { IconButton(leave) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, BACK) } },
                actions = {
                    if (files.available) IconButton({ files.refresh() }, enabled = !files.refreshing(directory)) {
                        Icon(Icons.Rounded.Refresh, REFRESH)
                    }
                },
            )
        },
    ) { padding ->
        Column(Modifier.fillMaxSize().padding(padding)) {
            if (!files.available) {
                Notice(UNAVAILABLE, Modifier.padding(gutter), Tone.Warning)
                return@Column
            }
            Breadcrumbs(place.label, directory, files::enter)
            val listing = files.listings[directory] ?: Load.Loading
            if (files.refreshing(directory) && listing is Load.Done) LinearProgressIndicator(Modifier.fillMaxWidth())
            Loaded(listing, READING, { files.refresh() }) { found ->
                Entries(found, files, files::enter, files::open)
            }
        }
    }
}

@Composable
private fun Breadcrumbs(label: String, directory: String, enter: (String) -> Unit) {
    val parts = if (directory == ROOT) emptyList() else directory.split('/')
    val crumbs = listOf(label to ROOT) + parts.mapIndexed { index, name -> name to parts.take(index + 1).joinToString("/") }
    LazyRow(
        contentPadding = PaddingValues(horizontal = gutter / 2),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        itemsIndexed(crumbs, key = { _, crumb -> crumb.second }) { index, (name, path) ->
            Row(verticalAlignment = Alignment.CenterVertically) {
                if (index > 0) Icon(Icons.Rounded.ChevronRight, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
                TextButton({ enter(path) }, enabled = path != directory) {
                    Text(name, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
        }
    }
}

@Composable
private fun Entries(listing: Listing, files: ProjectFilesState, enter: (String) -> Unit, open: (Entry) -> Unit) {
    val context = LocalContext.current
    LazyColumn(Modifier.fillMaxSize(), files.scroll(files.directory), PaddingValues(bottom = gutter)) {
        if (listing.truncated) item("truncated") { Notice(TRUNCATED, Modifier.padding(gutter), Tone.Warning) }
        if (listing.entries.isEmpty()) item("empty") { Text(EMPTY, Modifier.padding(gutter)) }
        items(listing.entries, key = Entry::path) { entry ->
            val details = buildList {
                when {
                    entry.kind == Kind.Directory -> add(FOLDER)
                    entry.kind == Kind.Unknown -> add(CANNOT_OPEN)
                    else -> add(Formatter.formatShortFileSize(context, entry.bytes))
                }
                if (entry.kind == Kind.File && !entry.editable) add(TOO_LARGE_HERE)
                if (entry.symlink) add(LINK)
                if (entry.ignored) add(IGNORED)
            }.joinToString(" · ")
            val enabled = entry.kind == Kind.Directory || entry.editable
            ListItem(
                headlineContent = { Text(entry.name, maxLines = 2, overflow = TextOverflow.Ellipsis) },
                supportingContent = { Text(details, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                leadingContent = {
                    Icon(
                        when {
                            entry.kind == Kind.Directory -> Icons.Rounded.Folder
                            entry.kind == Kind.Unknown -> Icons.Rounded.Block
                            entry.symlink -> Icons.Rounded.Link
                            else -> Icons.Rounded.Description
                        },
                        null,
                    )
                },
                modifier = Modifier
                    .alpha(if (entry.ignored || !enabled) DIMMED else 1f)
                    .clickable(enabled = enabled) { if (entry.kind == Kind.Directory) enter(entry.path) else open(entry) },
            )
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Editor(files: ProjectFilesState, open: OpenFile) {
    val name = open.entry.name
    val snackbar = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    val clipboard = LocalClipboard.current
    var leaving by rememberSaveable(open.entry.path) { mutableStateOf(false) }
    var discarding by rememberSaveable(open.entry.path) { mutableStateOf(false) }
    var menu by remember { mutableStateOf(false) }
    val close = {
        if (open.dirty) {
            leaving = true
        } else files.closeFile()
    }
    val canSave = open.dirty && !open.saving && !open.conflict

    fun copy() {
        val text = open.text.text.toString()
        scope.launch {
            clipboard.setClipEntry(ClipEntry(ClipData.newPlainText(name, text)))
            if (Build.VERSION.SDK_INT < COPY_HINT_SDK) snackbar.showSnackbar(COPIED)
        }
    }

    fun reload() {
        if (open.dirty) discarding = true else files.reload()
    }

    BackHandler(onBack = close)
    Scaffold(
        modifier = Modifier.imePadding(),
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(name, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        val status = when {
                            open.saving -> SAVING
                            open.dirty -> EDITED
                            else -> parentOf(open.entry.path)
                        }
                        if (status.isNotEmpty()) Text(
                            status, Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                            maxLines = 1, overflow = TextOverflow.Ellipsis,
                            style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                },
                navigationIcon = { IconButton(close) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, CLOSE) } },
                actions = {
                    TextButton({ files.save() }, enabled = canSave) { Text(if (open.saving) SAVING else SAVE) }
                    IconButton({ menu = true }) { Icon(Icons.Rounded.MoreVert, MORE) }
                    DropdownMenu(menu, { menu = false }) {
                        DropdownMenuItem(
                            { Text(if (open.dirty) DISCARD_CHANGES else RELOAD) },
                            { menu = false; reload() },
                            enabled = !open.saving,
                        )
                        DropdownMenuItem(
                            { Text(COPY) }, { menu = false; copy() },
                            enabled = open.state == FileState.Ready,
                        )
                    }
                },
            )
        },
        snackbarHost = { SnackbarHost(snackbar) },
    ) { padding ->
        Column(Modifier.fillMaxSize().padding(padding)) {
            if (open.saving) LinearProgressIndicator(Modifier.fillMaxWidth())
            if (open.conflict) {
                Notice(CONFLICT, Modifier.padding(horizontal = gutter, vertical = gutter / 2), Tone.Danger)
                Row(Modifier.padding(horizontal = gutter), horizontalArrangement = Arrangement.spacedBy(gutter / 2)) {
                    TextButton({ copy() }) { Text(COPY_MINE) }
                    TextButton({ reload() }) { Text(RELOAD) }
                }
            }
            open.error?.let { message ->
                Notice(message, Modifier.padding(horizontal = gutter, vertical = gutter / 2), Tone.Danger)
                Row(Modifier.padding(horizontal = gutter), horizontalArrangement = Arrangement.spacedBy(gutter / 2)) {
                    TextButton({ files.save() }, enabled = canSave) { Text(TRY_SAVE) }
                    TextButton(files::dismissError) { Text(DISMISS) }
                }
            }
            when (val state = open.state) {
                FileState.Reading -> Loading(OPENING)
                is FileState.Refused -> Notice(
                    state.message, Modifier.padding(gutter), if (state.retry) Tone.Danger else Tone.Warning,
                    if (state.retry) files::reload else null,
                )
                FileState.Ready -> BasicTextField(
                    open.text,
                    Modifier.fillMaxSize().padding(gutter),
                    textStyle = MaterialTheme.typography.bodyMedium.copy(
                        fontFamily = FontFamily.Monospace, color = MaterialTheme.colorScheme.onSurface,
                    ),
                    keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.None, autoCorrectEnabled = false),
                    cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
                )
            }
        }
    }
    if (leaving) AlertDialog(
        onDismissRequest = { leaving = false },
        title = { Text(UNSAVED_TITLE) },
        text = { Text("$name has changes that are not saved.") },
        confirmButton = {
            if (!open.conflict) TextButton({ leaving = false; files.save(closeAfter = true) }, enabled = !open.saving) { Text(SAVE) }
        },
        dismissButton = {
            Row {
                TextButton({ leaving = false }) { Text(KEEP_EDITING) }
                TextButton({ leaving = false; files.closeFile() }) {
                    Text(DISCARD, color = MaterialTheme.colorScheme.error)
                }
            }
        },
    )
    if (discarding) AlertDialog(
        onDismissRequest = { discarding = false },
        title = { Text(DISCARD_TITLE) },
        text = { Text("Your edits to $name are replaced by the version on the server.") },
        confirmButton = {
            TextButton({ discarding = false; files.reload() }) { Text(DISCARD, color = MaterialTheme.colorScheme.error) }
        },
        dismissButton = { TextButton({ discarding = false }) { Text(KEEP_EDITING) } },
    )
}
