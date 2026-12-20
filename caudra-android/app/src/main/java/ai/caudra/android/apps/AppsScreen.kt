package ai.caudra.android.apps

import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.grid.rememberLazyGridState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.ArrowForward
import androidx.compose.material.icons.rounded.Build
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.MoreVert
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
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
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.currentStateAsState
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.map

@Composable
fun AppsScreen(client: ServerClient, server: Server, requested: String? = null, consumed: () -> Unit = {}) {
    key(server.id) { Catalog(client, server, requested, consumed) }
}

@Composable
private fun Catalog(client: ServerClient, server: Server, requested: String?, consumed: () -> Unit) {
    val api = remember(client, server) { AppsApi(client, server) }
    val lifecycle by LocalLifecycleOwner.current.lifecycle.currentStateAsState()
    var selected by rememberSaveable { mutableStateOf<String?>(null) }
    var apps by remember { mutableStateOf<List<AppSummary>?>(null) }
    var refresh by remember { mutableIntStateOf(0) }
    var loading by remember { mutableStateOf(true) }
    var failed by remember { mutableStateOf(false) }
    var search by rememberSaveable { mutableStateOf("") }
    val grid = rememberLazyGridState()
    if (lifecycle != Lifecycle.State.RESUMED) return
    LaunchedEffect(requested, apps) {
        if (requested != null && apps != null) {
            selected = apps?.firstOrNull { it.name == requested }?.versionPath
            consumed()
        }
    }
    val app = selected?.let { path -> apps?.firstOrNull { it.versionPath == path } }
    if (app != null) {
        key(app.name, app.revision) { AppPage(api, app, close = { selected = null }) }
        return
    }
    LaunchedEffect(api) {
        client.appClocks(server).drop(1).collect { refresh++ }
    }
    val changesAt = apps?.mapNotNull { it.changesAt }?.minOrNull()
    if (changesAt != null) LaunchedEffect(changesAt) {
        delay((changesAt - System.currentTimeMillis()).coerceAtLeast(0))
        refresh++
    }
    LaunchedEffect(api, refresh) {
        loading = true
        failed = false
        try {
            val latest = api.list()
            if (selected != null && latest.none { it.versionPath == selected }) selected = null
            apps = latest
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            failed = true
            apps = null
        } finally {
            loading = false
        }
    }
    Column(Modifier.fillMaxSize()) {
        Row(
            Modifier.fillMaxWidth().padding(start = 20.dp, end = 12.dp, top = 8.dp, bottom = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("Apps", Modifier.weight(1f), style = MaterialTheme.typography.headlineLarge, fontWeight = FontWeight.SemiBold)
            IconButton(onClick = { refresh++ }, enabled = !loading) { Icon(Icons.Rounded.Refresh, "Refresh apps") }
        }
        val listing = apps
        when {
            failed -> AppNotice("Couldn’t load apps from ${server.name}.", retry = { refresh++ })
            listing == null -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
            listing.isEmpty() -> AppNotice("No apps yet. Ask the agent in a session to make one for you.")
            else -> {
                OutlinedTextField(
                    value = search,
                    onValueChange = { search = it; grid.requestScrollToItem(0) },
                    modifier = Modifier.fillMaxWidth().padding(horizontal = 20.dp),
                    placeholder = { Text("Search apps and tools") },
                    leadingIcon = { Icon(Icons.Rounded.Search, null) },
                    trailingIcon = {
                        if (search.isNotEmpty()) IconButton(onClick = { search = ""; grid.requestScrollToItem(0) }) {
                            Icon(Icons.Rounded.Close, "Clear search")
                        }
                    },
                    singleLine = true,
                    shape = RoundedCornerShape(24.dp),
                )
                if (loading) LinearProgressIndicator(Modifier.fillMaxWidth().padding(top = 8.dp))
                val matches = remember(listing, search) { listing.filter { it.matches(search.trim()) } }
                if (matches.isEmpty()) AppNotice("No apps match your search.")
                LazyVerticalGrid(
                    columns = GridCells.Adaptive(272.dp),
                    state = grid,
                    contentPadding = PaddingValues(20.dp),
                    horizontalArrangement = Arrangement.spacedBy(16.dp),
                    verticalArrangement = Arrangement.spacedBy(16.dp),
                ) {
                    items(matches, key = { it.name }) { item ->
                        AppTile(item, open = { selected = item.versionPath })
                    }
                }
            }
        }
    }
}

@Composable
internal fun AppNotice(message: String, retry: (() -> Unit)? = null) {
    Column(Modifier.padding(24.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
        Text(message, style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
        if (retry != null) OutlinedButton(onClick = retry) { Text("Try again") }
    }
}

@Composable
internal fun AppTile(app: AppSummary, open: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Surface(onClick = open, color = colors.surfaceContainer, shape = RoundedCornerShape(28.dp)) {
        Column(Modifier.padding(20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Surface(Modifier.size(48.dp), shape = RoundedCornerShape(16.dp), color = colors.primaryContainer) {
                    Box(contentAlignment = Alignment.Center) {
                        Text(app.name.take(1).uppercase(), style = MaterialTheme.typography.titleLarge, color = colors.onPrimaryContainer)
                    }
                }
                Text(app.name, Modifier.weight(1f), style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.SemiBold)
                Icon(Icons.AutoMirrored.Rounded.ArrowForward, null, tint = colors.primary)
            }
            if (app.description.isNotBlank()) Text(app.description, color = colors.onSurfaceVariant)
            if (app.health != Health.Ok) HealthBadge(app.health)
            val count = when (app.tools.size) {
                0 -> "No tools"
                1 -> "1 tool"
                else -> "${app.tools.size} tools"
            }
            val action = if (app.ui) "Open app · $count" else count
            Text(app.running?.let { "Running $it" } ?: action, style = MaterialTheme.typography.labelLarge, color = colors.primary)
        }
    }
}

private enum class Management(val title: String) { Details("App details"), Runs("Recent runs") }

@Composable
private fun AppPage(api: AppsApi, app: AppSummary, close: () -> Unit) {
    var tools by rememberSaveable { mutableStateOf(!app.ui) }
    var tool by rememberSaveable { mutableStateOf<String?>(null) }
    var management by rememberSaveable { mutableStateOf<Management?>(null) }
    var refresh by remember { mutableIntStateOf(0) }
    val page = management
    if (page != null) LaunchedEffect(api, app.name) {
        api.client.appClocks(api.server).map { it[app.name] }.distinctUntilChanged().drop(1).collect { refresh++ }
    }
    val selected = app.tools.firstOrNull { it.name == tool }
    fun back() {
        when {
            page != null -> management = null
            selected != null -> tool = null
            app.ui && tools -> tools = false
            else -> close()
        }
    }
    BackHandler(onBack = ::back)
    Column(Modifier.fillMaxSize()) {
        Row(Modifier.padding(horizontal = 8.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            IconButton(onClick = ::back) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
            Column(Modifier.weight(1f)) {
                Text(page?.title ?: app.name, style = MaterialTheme.typography.titleLarge, maxLines = 2, overflow = TextOverflow.Ellipsis)
                if (page != null) Text(app.name, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            if (page != null) {
                IconButton({ refresh++ }) { Icon(Icons.Rounded.Refresh, "Refresh ${page.title.lowercase()}") }
            } else if (selected == null) {
                if (!tools && app.tools.isNotEmpty()) TextButton(onClick = { tools = true }) {
                    Icon(Icons.Rounded.Build, null, Modifier.size(18.dp))
                    Text("Tools", Modifier.padding(start = 8.dp))
                }
                Box {
                    var expanded by remember { mutableStateOf(false) }
                    IconButton({ expanded = true }) { Icon(Icons.Rounded.MoreVert, "Manage app") }
                    DropdownMenu(expanded, onDismissRequest = { expanded = false }) {
                        Management.entries.forEach { destination ->
                            DropdownMenuItem(text = { Text(destination.title) }, onClick = {
                                expanded = false
                                management = destination
                            })
                        }
                    }
                }
            }
        }
        when {
            page == Management.Details -> AppDetails(api, app, refresh)
            page == Management.Runs -> AppRuns(api, app, refresh)
            selected != null -> ToolRunner(api, app, selected)
            !tools -> AppFrame(api, app)
            else -> LazyColumn(contentPadding = PaddingValues(20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                if (app.description.isNotBlank()) item { Text(app.description, color = MaterialTheme.colorScheme.onSurfaceVariant) }
                item { Text("Tools", style = MaterialTheme.typography.headlineSmall) }
                if (app.tools.isEmpty()) item { Text("This app has no tools to run.") }
                items(app.tools, key = { it.name }) { entry ->
                    Surface(
                        onClick = { tool = entry.name }, shape = MaterialTheme.shapes.extraLarge,
                        modifier = Modifier.fillMaxWidth(), color = MaterialTheme.colorScheme.surfaceContainer,
                    ) {
                        Column(Modifier.padding(20.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            Text(entry.name, style = MaterialTheme.typography.titleMedium)
                            if (entry.description.isNotBlank()) Text(entry.description)
                            val access = when {
                                entry.destructive -> "Can delete or overwrite data"
                                entry.readOnly -> "Read-only"
                                else -> "Can change data"
                            }
                            Text(access, color = if (entry.destructive) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.primary)
                        }
                    }
                }
            }
        }
    }
}
