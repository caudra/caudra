package ai.caudra.android

import ai.caudra.android.apps.AppsScreen
import ai.caudra.android.chat.ChatScreen
import ai.caudra.android.chat.Incognito
import ai.caudra.android.files.ProjectFiles
import ai.caudra.android.inbox.Inbox
import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import ai.caudra.android.network.vault
import ai.caudra.android.notifications.NotificationSetup
import ai.caudra.android.notifications.NotificationTarget
import ai.caudra.android.notifications.Notifications
import ai.caudra.android.notifications.WithAlertSettings
import ai.caudra.android.notifications.WithSessionFollows
import ai.caudra.android.share.ShareDestination
import ai.caudra.android.terminal.Terminals
import ai.caudra.android.workspace.ArchivedSessions
import ai.caudra.android.workspace.Place
import ai.caudra.android.workspace.SessionActions
import ai.caudra.android.workspace.catalog
import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.os.Build
import android.os.Bundle
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Apps
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.Home
import androidx.compose.material.icons.rounded.Inbox
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material.icons.rounded.Workspaces
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationRail
import androidx.compose.material3.NavigationRailItem
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.withResumed
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch

private const val NOTIFICATION_PROMPTED = "notificationPermissionRequested"

class MainActivity : GuardedActivity() {
    private val model by viewModels<HubModel>()
    private val notifications = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted && model.state.value.active != null) model.push.sync()
    }
    private val connectivity by lazy { getSystemService(ConnectivityManager::class.java) }
    private val changes = object : ConnectivityManager.NetworkCallback() {
        private var addresses: Pair<Network, LinkProperties>? = null
        override fun onLinkPropertiesChanged(network: Network, properties: LinkProperties) {
            val next = network to properties
            if (addresses != null && addresses != next) changed()
            addresses = next
        }
        override fun onLost(network: Network) {
            addresses = null
            changed()
        }
        private fun changed() = runOnUiThread { model.networkChanged() }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        val splash = installSplashScreen()
        super.onCreate(savedInstanceState)
        splash.setKeepOnScreenCondition { !vault.access.value.locked && !model.state.value.ready }
        enableEdgeToEdge()
        if (savedInstanceState == null) receive(intent)
        setContent {
            CompositionLocalProvider(LocalPhone provides model.phone.value) {
                GuardedContent {
                    val state by model.state.collectAsStateWithLifecycle()
                    val server = state.active
                    when {
                        !state.ready || (state.busy && !state.pairing) -> Loading()
                        state.pairing -> Pairing(state.busy, state.problem, server?.let { { model.pairing(false) } }, model::pair)
                        server != null -> key(server.id) {
                            val store = model.drafts(server).messages
                            val drafts by store.saved.collectAsStateWithLifecycle()
                            val problem by store.problem.collectAsStateWithLifecycle()
                            LaunchedEffect(problem) { problem?.let { Toast.makeText(this@MainActivity, it.message, Toast.LENGTH_LONG).show() } }
                            if (drafts == null) Loading() else CompositionLocalProvider(LocalDrafts provides drafts.orEmpty()) {
                                WithAlertSettings(model.client, server) {
                                    WithSessionFollows(model.push, server) { Dashboard(model, state, server) }
                                }
                            }
                        }
                        else -> Surface(Modifier.fillMaxSize()) { Text(state.problem.orEmpty(), Modifier.safeDrawingPadding().padding(24.dp)) }
                    }
                }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        receive(intent)
        model.takeNotification()
    }

    private fun requestStartupNotifications() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        lifecycleScope.launch {
            model.state.first { it.ready }
            lifecycle.withResumed {
                if (model.shares.active || model.state.value.link != null) return@withResumed
                val preferences = getSharedPreferences("navigation", MODE_PRIVATE)
                if (preferences.getBoolean(NOTIFICATION_PROMPTED, false)) return@withResumed
                preferences.edit().putBoolean(NOTIFICATION_PROMPTED, true).apply()
                val permission = Manifest.permission.POST_NOTIFICATIONS
                if (checkSelfPermission(permission) != PackageManager.PERMISSION_GRANTED && !shouldShowRequestPermissionRationale(permission)) {
                    notifications.launch(permission)
                }
            }
        }
    }

    private fun receive(incoming: Intent) {
        if (incoming.action == Intent.ACTION_MAIN || incoming.action == null) return requestStartupNotifications()
        if (incoming.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return
        if (incoming.action == shortcutAction) {
            setIntent(Intent(Intent.ACTION_MAIN))
            incoming.getStringExtra(SHORTCUT_ID)?.let(model::openShortcut)
            return
        }
        if (incoming.action != Intent.ACTION_SEND && incoming.action != Intent.ACTION_SEND_MULTIPLE) return
        setIntent(Intent(Intent.ACTION_MAIN))
        model.consumedLink()
        val target = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && !vault.access.value.enabled) {
            incoming.getStringExtra(Intent.EXTRA_SHORTCUT_ID)
        } else null
        model.shares.receive(incoming, target)
    }

    override fun onStart() {
        super.onStart()
        model.foreground(true)
        connectivity.registerDefaultNetworkCallback(changes)
    }

    override fun onStop() {
        connectivity.unregisterNetworkCallback(changes)
        model.foreground(false)
        super.onStop()
    }
}

private enum class Tab(val title: Int, val icon: ImageVector) {
    Home(R.string.home, Icons.Rounded.Home), Workspace(R.string.workspace, Icons.Rounded.Workspaces), Apps(R.string.apps, Icons.Rounded.Apps)
}

private enum class Overlay { Terminals, ResumeTerminal, Inbox, Archived, Notifications, Settings }
private data class Conversation(val session: Session?)

internal fun HubState.resolve(server: Server, node: String, id: String, blocker: String? = null): Session? {
    if (server != active || offline || node.isBlank() || id.isBlank() || (blocker != null && !live)) return null
    val row = sessions?.singleOrNull { it.id == id && (it.node == node || it.host == node) } ?: return null
    if (blocker != null && (blocker == "unknown" || row.status != "waiting" || row.blocker != blocker)) return null
    return row
}

private val fileLocation = listSaver<Place?, String>(
    save = { if (it == null) emptyList() else listOf(it.label, it.root, it.project, it.tree.orEmpty(), it.branch.orEmpty(), it.node, it.machine) },
    restore = { Place(it[0], it[1], it[2], it[3].ifEmpty { null }, it[4].ifEmpty { null }, it[5], it[6]) },
)

private const val SERVER_TAG_LENGTH = 6

internal fun Server.label(servers: List<Server>): String {
    val matches = servers.filter { it.id != id && it.name == name }
    if (matches.isEmpty()) return name
    val length = matches.maxOf { it.id.commonPrefixWith(id).length + 1 }.coerceAtLeast(SERVER_TAG_LENGTH)
    return "$name · ${id.take(length)}"
}

@Composable
private fun Loading() {
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
}

@Composable
private fun Dashboard(model: HubModel, state: HubState, server: Server) {
    var tab by rememberSaveable { mutableStateOf(Tab.Home) }
    var filter by rememberSaveable { mutableStateOf(Filter.All) }
    var menu by remember { mutableStateOf(false) }
    var selected by rememberSaveable { mutableStateOf<String?>(null) }
    var destinationKey by rememberSaveable { mutableStateOf<String?>(null) }
    var workspaceTarget by rememberSaveable { mutableStateOf<String?>(null) }
    var files by rememberSaveable(stateSaver = fileLocation) { mutableStateOf<Place?>(null) }
    var projectRefresh by remember { mutableIntStateOf(0) }
    var projects by rememberSaveable { mutableStateOf(false) }
    var appLink by remember { mutableStateOf<String?>(null) }
    var draftGeneration by rememberSaveable { mutableIntStateOf(0) }
    val outbox = model.outbox(server)
    val pending by outbox.entries.collectAsStateWithLifecycle()
    val held = remember(pending) {
        pending.orEmpty().distinctBy { it.node to it.session }.map { entry ->
            Session(entry.session, entry.node, entry.title, "", "", "idle", 0)
        }
    }
    val conversation = remember(selected, state.sessions == null, pending == null) {
        selected?.let { route ->
            if (route.isEmpty()) Conversation(null) else (state.sessions?.find { it.key == route } ?: held.find { it.key == route })?.let(::Conversation)
        }
    }
    var overlay by rememberSaveable { mutableStateOf<Overlay?>(null) }
    var fromInbox by rememberSaveable { mutableStateOf(false) }
    val sessions = remember(state.sessions, state.live, state.seen) {
        val seen = state.seen
        if (!state.live || seen == null) state.sessions
        else state.sessions?.map { if (seen.isNew(it)) it.copy(unseen = true) else it }
    }
    val holder = rememberSaveableStateHolder()
    val snackbar = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    fun workspace(showProjects: Boolean) {
        fromInbox = false
        overlay = null
        selected = null
        holder.removeState(Tab.Workspace)
        projects = showProjects
        workspaceTarget = null
        filter = if (projects) Filter.All else openingFilter(state.sessions.orEmpty())
        tab = Tab.Workspace
    }
    var terminalList by remember { mutableIntStateOf(0) }
    fun terminals() { terminalList++; overlay = Overlay.Terminals }
    val actions = remember { SessionActions(model.client, server) }
    var saving by remember { mutableStateOf(false) }
    fun change(row: Session, action: SessionChange, undo: Boolean = false) {
        if (saving || state.offline) return
        saving = true
        snackbar.currentSnackbarData?.dismiss()
        scope.launch {
            try {
                val label = when (action) {
                    SessionChange.Pin -> {
                        actions.pin(row, if (undo) row.pinned else !row.pinned)
                        if (row.pinned) "Session unpinned" else "Session pinned"
                    }
                    SessionChange.Archive -> {
                        actions.archive(row, !undo)
                        if (!undo && selected == row.key) selected = null
                        "Session archived"
                    }
                }
                model.refresh()
                if (!undo) scope.launch {
                    if (snackbar.showSnackbar(label, "Undo", duration = SnackbarDuration.Long) == SnackbarResult.ActionPerformed) {
                        change(row, action, undo = true)
                    }
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                model.refresh()
                scope.launch { snackbar.showSnackbar("Couldn’t confirm the change. Check the session list.") }
            } finally {
                saving = false
            }
        }
    }
    val share by model.shares.state.collectAsStateWithLifecycle()
    if (state.showingPrivate || files != null) {
        LaunchedEffect(share != null, state.link) {
            val action = when {
                share != null -> "choose where to share"
                state.link is ShortcutLink -> "open the shortcut"
                state.link != null -> "open the notification"
                else -> return@LaunchedEffect
            }
            val screen = if (state.showingPrivate) "incognito chat" else "the file explorer"
            Toast.makeText(model.getApplication(), "Leave $screen to $action.", Toast.LENGTH_LONG).show()
        }
    }
    if (state.showingPrivate && state.incognito != null) {
        Incognito(state.incognito, model::hidePrivate)
        return
    }
    val checkout = files
    if (checkout != null) {
        ProjectFiles(model.client, server, checkout) { files = null; projectRefresh++ }
        return
    }
    if (share != null) {
        ShareDestination(model, state, server, share!!, { session, place ->
            overlay = null
            menu = false
            destinationKey = place?.key
            if (session != null) model.opened(session)
            selected = session?.key.orEmpty()
            draftGeneration++
        }, { projectRefresh++ })
        return
    }
    LaunchedEffect(state.link, state.sessions, state.offline) {
        val link = state.link ?: return@LaunchedEffect
        fromInbox = false
        if (link is ShortcutLink) {
            if (state.sessions == null && !state.offline) return@LaunchedEffect
            model.consumedLink()
            val row = if (link.id == NEW_SESSION) null else state.shortcutSession(link.id)
            if (state.offline || (link.id != NEW_SESSION && row == null)) {
                val message = if (state.offline) "Reconnect to open this shortcut." else "This chat isn’t available on this computer."
                Toast.makeText(model.getApplication(), message, Toast.LENGTH_LONG).show()
                return@LaunchedEffect
            }
            menu = false
            overlay = null
            tab = Tab.Home
            destinationKey = null
            if (row != null) model.opened(row) else draftGeneration++
            selected = row?.key.orEmpty()
            return@LaunchedEffect
        }
        if (link !is NotificationLink) return@LaunchedEffect
        if (link.server != server) {
            if (link.server in state.servers) model.select(link.server, notification = link) else model.consumedLink()
            return@LaunchedEffect
        }
        val target = link.target
        if (target is NotificationTarget.Chat && state.sessions == null && !state.offline) return@LaunchedEffect
        model.consumedLink()
        menu = false
        overlay = null
        tab = Tab.Home
        selected = null
        when (target) {
            is NotificationTarget.Chat -> {
                val row = state.resolve(server, target.node, target.session)
                if (row == null) scope.launch { snackbar.showSnackbar("This chat isn’t available on this computer.") }
                else { model.opened(row); selected = row.key }
            }
            is NotificationTarget.App -> { tab = Tab.Apps; appLink = target.name }
            NotificationTarget.Inbox -> overlay = Overlay.Inbox
            NotificationTarget.Home -> Unit
        }
    }
    fun showChat(row: Session) {
        model.opened(row)
        selected = row.key
    }
    fun open(row: Session) {
        val target = model.state.value.resolve(server, row.node, row.id, row.blocker)
        if (target?.node == row.node) showChat(target)
        else Toast.makeText(model.getApplication(), "This session changed. Check the session list.", Toast.LENGTH_SHORT).show()
    }
    val destination = overlay
    if (destination != null) {
        BackHandler { overlay = null }
        when (destination) {
            Overlay.Terminals, Overlay.ResumeTerminal -> NavigationGestures(!state.offline, { workspace(false) }, { workspace(true) }, ::terminals) {
                key(destination, terminalList) { Terminals(model.client, server,
                    state.terminal.takeIf { destination == Overlay.ResumeTerminal }, model::attached) { overlay = null; model.refresh() } }
            }
            Overlay.Settings, Overlay.Notifications -> {
                val status by model.push.status.collectAsStateWithLifecycle()
                val name = server.label(state.servers)
                SettingsScreen(
                    computer = name, offline = state.offline, origin = model.client.lastOrigin(server), push = status,
                    previews = state.keepPreviews, update = model.phone::update, keep = { model.previews(server, it) },
                    reconnect = model::refresh, forget = { model.forget(server) }, alerts = destination == Overlay.Notifications,
                    close = { overlay = null },
                ) { Notifications(model.push, name) }
            }
            Overlay.Inbox -> holder.SaveableStateProvider(Overlay.Inbox) {
                Inbox(model.client, server, { request ->
                    val row = model.state.value.resolve(server, request.node, request.session, request.blocker)
                    if (row != null) {
                        fromInbox = true
                        overlay = null
                        showChat(row)
                    }
                    row != null
                }) { overlay = null }
            }
            Overlay.Archived -> ArchivedSessions(model.client, server, { overlay = null }, model::refresh)
        }
        return
    }
    val close = {
        selected = null
        if (fromInbox) { fromInbox = false; overlay = Overlay.Inbox }
        model.refresh()
    }
    if (tab == Tab.Home && selected == null && !menu && state.link == null && !state.offline && state.sessions != null) {
        NotificationSetup(model.push, server.label(state.servers)) { overlay = Overlay.Notifications }
    }
    val start: (String?) -> Unit = { destinationKey = it; selected = "" }
    val select: (Tab) -> Unit = { tab = it; selected = null; fromInbox = false }
    BackHandler(tab != Tab.Home || conversation != null) {
        if (conversation != null) close() else select(Tab.Home)
    }
    Surface(Modifier.fillMaxSize()) {
        BoxWithConstraints(Modifier.fillMaxSize()) {
            val wide = maxWidth >= 840.dp
            Row {
                if (wide || conversation == null) {
                    if (wide) NavigationRail {
                        Tab.entries.forEach { item ->
                            NavigationRailItem(tab == item, { select(item) }, { Icon(item.icon, null) }, label = { Text(stringResource(item.title)) })
                        }
                    }
                    SessionPane(wide && conversation != null, this@BoxWithConstraints.maxWidth) {
                        val insets = WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal + WindowInsetsSides.Top)
                        Column(Modifier.weight(1f).windowInsetsPadding(insets).widthIn(max = 780.dp).align(Alignment.CenterHorizontally)) {
                            Row(Modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 4.dp), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                                TextButton({ menu = true }, Modifier.weight(1f, fill = false)) {
                                    Text(server.label(state.servers), Modifier.weight(1f, fill = false), style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
                                    Icon(Icons.Rounded.ExpandMore, "Switch server")
                                }
                                Row {
                                    IconButton({ overlay = Overlay.Inbox }) { Icon(Icons.Rounded.Inbox, "Inbox") }
                                    IconButton({ overlay = Overlay.Terminals }) { Icon(Icons.Rounded.Terminal, "Terminals") }
                                    if (tab != Tab.Apps) IconButton({ projectRefresh++; model.refresh() }) { Icon(Icons.Rounded.Refresh, "Refresh sessions") }
                                }
                            }
                            state.problem?.let { Text(it, Modifier.padding(20.dp, 8.dp), color = MaterialTheme.colorScheme.error) }
                            if (tab == Tab.Home && state.incognito != null) {
                                TextButton({ model.openPrivate() }, Modifier.padding(horizontal = 12.dp)) { Text("Resume incognito chat") }
                            }
                            if (tab == Tab.Home && conversation == null && held.isNotEmpty()) {
                                QueuedChats(held, ::showChat)
                            }
                            Box(Modifier.fillMaxSize()) {
                                holder.SaveableStateProvider(tab) {
                                    when {
                                        tab == Tab.Apps -> AppsScreen(model.client, server, appLink) { appLink = null }
                                        state.offline -> OfflineHome(state.saved, model::refresh)
                                        sessions == null -> Loading()
                                        tab == Tab.Home -> Home(sessions, state.last, ::open, {
                                            holder.removeState(Tab.Workspace)
                                            workspaceTarget = null
                                            projects = false
                                            filter = it
                                            select(Tab.Workspace)
                                        }, state.terminal?.title) { overlay = Overlay.ResumeTerminal }
                                        else -> Workspace(sessions, filter, { filter = it }, ::open, { row, action -> change(row, action) },
                                            { overlay = Overlay.Archived }, workspaceTarget, { workspaceTarget = it }, projectRefresh, { files = it }, initialProjects = projects) {
                                            catalog(server.name) { model.client.request(server, "GET", it) }
                                        }
                                    }
                                }
                                if (tab != Tab.Apps && !state.offline && state.sessions != null && (tab == Tab.Workspace || state.sessions.isNotEmpty())) {
                                    val target = workspaceTarget.takeIf { tab == Tab.Workspace }
                                    ExtendedFloatingActionButton({ start(target) }, Modifier.align(Alignment.BottomEnd).padding(20.dp)) {
                                        Icon(Icons.Rounded.Add, null)
                                        Text(if (target == null) stringResource(R.string.new_session) else "New session here", Modifier.padding(start = 8.dp))
                                    }
                                } else if (tab != Tab.Apps && !state.offline && state.sessions?.isEmpty() == true) {
                                    Button({ start(null) }, Modifier.align(Alignment.Center)) { Text(stringResource(R.string.new_session)) }
                                }
                                SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter))
                            }
                        }
                        if (!wide) NavigationBar {
                            Tab.entries.forEach { item ->
                                NavigationBarItem(tab == item, { select(item) }, { Icon(item.icon, null) }, label = { Text(stringResource(item.title)) })
                            }
                        }
                    }
                }
                conversation?.let { chat ->
                    Box(Modifier.weight(1f)) {
                        NavigationGestures(!state.offline && !menu, { workspace(false) }, { workspace(true) }, ::terminals) {
                            key(selected, destinationKey, draftGeneration) {
                                ChatScreen(model.client, server, chat.session, if (state.offline) emptyList() else sessions.orEmpty(),
                                    model.drafts(server), outbox, close, model::opened, ::open, destinationKey, state.last, model.launches(server), model.push,
                                    presented = if (menu || state.link != null || !state.live) null else ({ model.presented(server, it) }),
                                    startPrivate = if (state.incognito == null) ({ place -> close(); model.openPrivate(place) }) else null)
                            }
                        }
                    }
                }
            }
        }
    }
    if (menu) Servers(state.servers, server, model.client::lastOrigin, { menu = false }, { menu = false; model.select(it) },
        { menu = false; model.pairing(true) }, { menu = false; overlay = Overlay.Settings })
}

@Composable
private fun QueuedChats(held: List<Session>, open: (Session) -> Unit) {
    var choosing by remember { mutableStateOf(false) }
    TextButton({ if (held.size == 1) open(held.first()) else choosing = true }, Modifier.padding(horizontal = 12.dp)) {
        Text(if (held.size == 1) "Open to resume sending · ${held.first().title}" else "Queued messages in ${held.size} chats",
            maxLines = 2, overflow = TextOverflow.Ellipsis)
    }
    if (choosing) AlertDialog(onDismissRequest = { choosing = false }, title = { Text("Open to resume sending") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                held.forEach { row -> TextButton({ open(row) }) { Text(row.title) } }
            }
        }, confirmButton = { TextButton({ choosing = false }) { Text("Close") } })
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Servers(servers: List<Server>, current: Server, lastOrigin: (Server) -> String?, dismiss: () -> Unit, select: (Server) -> Unit, add: () -> Unit, settings: () -> Unit) {
    ModalBottomSheet(onDismissRequest = dismiss) {
        Column(Modifier.verticalScroll(rememberScrollState())) {
            Row(Modifier.fillMaxWidth().padding(horizontal = 24.dp), verticalAlignment = Alignment.CenterVertically) {
                Text("Computers", Modifier.weight(1f), style = MaterialTheme.typography.headlineSmall)
                TextButton(settings) { Text("Settings") }
            }
            servers.forEach { server ->
                TextButton({ if (current.id == server.id) dismiss() else select(server) }, Modifier.fillMaxWidth().padding(horizontal = 16.dp)) {
                    Column(Modifier.weight(1f)) {
                        Text(server.label(servers), style = MaterialTheme.typography.titleMedium)
                        if (servers.any { it.id != server.id && it.name == server.name }) {
                            lastOrigin(server)?.let { Text(it, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium) }
                        }
                    }
                    if (current.id == server.id) Icon(Icons.Rounded.Check, "Selected")
                }
            }
            TextButton(add, Modifier.padding(horizontal = 16.dp)) { Text("Connect another computer") }
        }
    }
}
