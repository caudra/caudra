package ai.caudra.android.terminal

import ai.caudra.android.SwipeAction
import ai.caudra.android.SwipeRow
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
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
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

private const val PROJECTS = "/api/n/self/projects"

internal data class TerminalChoice(val title: String, val cwd: String, val id: Long? = null, val exited: Boolean = false)

private fun String.directoryName() = trimEnd('/', '\\').substringAfterLast('/').substringAfterLast('\\').ifEmpty { this }

internal fun terminalInfo(item: JSONObject): TerminalChoice {
    val id = item.getLong("id")
    val cwd = item.getString("cwd")
    val name = item.opt("computer") as? String ?: item.opt("command") as? String ?: cwd.directoryName()
    return TerminalChoice("$name · $id", cwd, id, item.getBoolean("exited"))
}

internal fun checkouts(projects: JSONArray): List<TerminalChoice> = buildList {
    for (i in 0 until projects.length()) {
        val project = projects.getJSONObject(i)
        val name = project.getString("name")
        val trees = project.optJSONArray("worktrees")
        if (trees == null) {
            add(TerminalChoice(name, project.getString("root")))
            continue
        }
        for (j in 0 until trees.length()) {
            val tree = trees.getJSONObject(j)
            val root = tree.getString("root")
            val branch = tree.opt("branch") as? String ?: root.directoryName()
            add(TerminalChoice("$name · $branch", root))
        }
    }
}

internal suspend fun ServerClient.runningTerminal(server: Server, preferred: Long): TerminalChoice? = try {
    val rows = JSONArray(request(server, "GET", TERMINALS))
    val running = List(rows.length()) { terminalInfo(rows.getJSONObject(it)) }.filterNot { it.exited }
    running.find { it.id == preferred } ?: running.firstOrNull()
} catch (cancelled: CancellationException) {
    throw cancelled
} catch (_: Exception) {
    null
}

@Composable
internal fun Terminals(client: ServerClient, server: Server, initial: TerminalChoice?, attached: (Long) -> Unit, onBack: () -> Unit) {
    key(server.id) {
        var selected by rememberSaveable(server.id) { mutableStateOf(initial?.id) }
        var title by rememberSaveable(server.id) { mutableStateOf(initial?.title.orEmpty()) }
        var direct by rememberSaveable(server.id) { mutableStateOf(initial != null) }
        var choosing by rememberSaveable(server.id) { mutableStateOf(false) }
        val id = selected
        val back: () -> Unit = {
            when {
                id != null && !direct -> selected = null
                choosing -> choosing = false
                else -> onBack()
            }
        }
        BackHandler(onBack = back)
        if (id != null) {
            LaunchedEffect(id) { attached(id) }
            val link = remember(client, id) { TerminalLink(client, server, id, title) }
            TerminalScreen(link, back) { direct = false; selected = null }
        } else key(choosing) {
            TerminalList(client, server, choosing, back, newShell = { choosing = true }) { terminal ->
                title = terminal.title
                selected = terminal.id
                choosing = false
            }
        }
    }
}

@Composable
private fun TerminalList(
    client: ServerClient,
    server: Server,
    choosing: Boolean,
    back: () -> Unit,
    newShell: () -> Unit,
    attach: (TerminalChoice) -> Unit,
) {
    val scope = rememberCoroutineScope()
    var refresh by remember { mutableIntStateOf(0) }
    var rows by remember { mutableStateOf(emptyList<TerminalChoice>()) }
    var busy by remember { mutableStateOf(true) }
    var error by remember { mutableStateOf<String?>(null) }
    var closing by remember { mutableStateOf<TerminalChoice?>(null) }

    suspend fun request(failure: String, action: suspend () -> Unit) {
        busy = true
        error = null
        try {
            action()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            error = failure
        } finally {
            busy = false
        }
    }

    LaunchedEffect(refresh) {
        val what = if (choosing) "checkouts" else "terminals"
        request("Couldn’t load $what from ${server.name}.") {
            val result = JSONArray(client.request(server, "GET", if (choosing) PROJECTS else TERMINALS))
            rows = if (choosing) checkouts(result) else List(result.length()) { terminalInfo(result.getJSONObject(it)) }
        }
    }

    fun select(row: TerminalChoice) {
        if (busy) return
        if (row.id != null) return attach(row)
        scope.launch {
            request("Couldn’t start a shell in ${row.cwd}.") {
                val body = JSONObject().put("cwd", row.cwd)
                attach(terminalInfo(JSONObject(client.request(server, "POST", TERMINALS, body))))
            }
        }
    }

    Surface(Modifier.fillMaxSize()) {
        Column(Modifier.safeDrawingPadding()) {
            Row(Modifier.fillMaxWidth().padding(8.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = back) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
                Text(if (choosing) "New shell" else "Terminals", Modifier.weight(1f), style = MaterialTheme.typography.titleLarge)
                IconButton(onClick = { refresh++ }, enabled = !busy) { Icon(Icons.Rounded.Refresh, "Refresh") }
                if (!choosing) TextButton(onClick = newShell, enabled = !busy) {
                    Icon(Icons.Rounded.Add, null)
                    Text("New shell")
                }
            }
            if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
            error?.let { Text(it, Modifier.padding(16.dp), color = MaterialTheme.colorScheme.error) }
            if (rows.isEmpty() && !busy && error == null) {
                val message = if (choosing) "Add a project on ${server.name} first." else "No terminals on ${server.name}."
                Text(message, Modifier.padding(16.dp))
            }
            LazyColumn {
                items(rows) { row ->
                    val end = if (choosing || busy) null else SwipeAction("End", Icons.Rounded.Close) { closing = row }
                    SwipeRow(end, null) { ListItem(
                        modifier = Modifier.clickable(enabled = !busy) { select(row) },
                        leadingContent = { Icon(if (choosing) Icons.Rounded.FolderOpen else Icons.Rounded.Terminal, null) },
                        headlineContent = { Text(row.title, maxLines = 2, overflow = TextOverflow.Ellipsis) },
                        supportingContent = { Text(if (row.exited) "Exited · ${row.cwd}" else row.cwd) },
                        trailingContent = {
                            if (!choosing) IconButton(onClick = { closing = row }, enabled = !busy) {
                                Icon(Icons.Rounded.Close, "End ${row.title}")
                            }
                        },
                    ) }
                }
            }
        }
    }
    closing?.let { row ->
        AlertDialog(
            onDismissRequest = { closing = null },
            title = { Text("End ${row.title}?") },
            text = { Text(if (row.exited) "This removes the terminal and its output." else "This stops the shell in ${row.cwd}.") },
            dismissButton = { TextButton(onClick = { closing = null }) { Text("Cancel") } },
            confirmButton = {
                TextButton(onClick = {
                    closing = null
                    scope.launch {
                        request("Couldn’t end ${row.title}.") {
                            client.request(server, "DELETE", "$TERMINALS/${row.id}")
                            rows = rows.filterNot { it.id == row.id }
                        }
                    }
                }) { Text("End") }
            },
        )
    }
}
