package ai.caudra.android

import ai.caudra.android.chat.AttachmentException
import ai.caudra.android.chat.ChatDrafts
import ai.caudra.android.chat.Draft
import ai.caudra.android.chat.DraftStores
import ai.caudra.android.chat.NEW_DRAFT
import ai.caudra.android.chat.Outbox
import ai.caudra.android.chat.PrivateChat
import ai.caudra.android.chat.PrivateStart
import ai.caudra.android.chat.RecentChats
import ai.caudra.android.chat.StartChoices
import ai.caudra.android.computers.ComputersApi
import ai.caudra.android.computers.ComputersModel
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerError
import ai.caudra.android.network.Session
import ai.caudra.android.network.unavailable
import ai.caudra.android.network.vault
import ai.caudra.android.notifications.NotificationTarget
import ai.caudra.android.notifications.PushManager
import ai.caudra.android.notifications.TrackerApplication
import ai.caudra.android.notifications.notificationTarget
import ai.caudra.android.share.Shares
import ai.caudra.android.share.mergeShare
import ai.caudra.android.terminal.TerminalChoice
import ai.caudra.android.terminal.runningTerminal
import ai.caudra.android.workspace.Launches
import ai.caudra.android.workspace.QueueApi
import android.app.Application
import android.content.Context
import android.widget.Toast
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.catch
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.plus
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

internal sealed interface LaunchLink
internal data class NotificationLink(val server: Server, val target: NotificationTarget) : LaunchLink
internal data class ShortcutLink(val id: String) : LaunchLink

internal data class HubState(
    val ready: Boolean = false,
    val servers: List<Server> = emptyList(),
    val active: Server? = null,
    val sessions: List<Session>? = null,
    val offline: Boolean = false,
    val live: Boolean = false,
    val overdue: Boolean = false,
    val refreshing: Boolean = false,
    val seen: Seen? = null,
    val saved: SavedSessions? = null,
    val keepPreviews: Boolean = true,
    val pairing: Boolean = false,
    val busy: Boolean = false,
    val problem: String? = null,
    val last: String? = null,
    val terminal: TerminalChoice? = null,
    val incognito: PrivateChat? = null,
    val showingPrivate: Boolean = false,
    val link: LaunchLink? = null,
) {
    /** The sessions shown are the ones this phone last knew, and the hub's own are on their way. */
    val updating get() = !live && !offline && !overdue
}

private class HubComputers(val server: String, val model: ComputersModel, val scope: CoroutineScope)

/** How long the last known sessions stand in for a hub that doesn't answer. */
private const val PATIENCE_MS = 5_000L

internal class HubModel(app: Application) : AndroidViewModel(app) {
    private val preferences = app.getSharedPreferences("navigation", Context.MODE_PRIVATE)
    private val cache = SessionCache(app)
    val phone = (app as TrackerApplication).phone
    val profiles = HubProfiles(app)
    private val outboxes = mutableMapOf<String, Outbox>()
    private val launches = mutableMapOf<String, Launches>()
    private val drafts = mutableMapOf<String, ChatDrafts>()
    private val mutable = MutableStateFlow(HubState())
    val state = mutable.asStateFlow()
    lateinit var client: ServerClient
        private set
    lateinit var push: PushManager
        private set
    val shares = Shares(app, viewModelScope)
    private var computers: HubComputers? = null
    private var observing: Job? = null
    private val reloads = MutableStateFlow(0)
    private var foreground = false
    private var started = false

    init {
        viewModelScope.launch(Dispatchers.IO) { app.publishShortcuts(state) }
        viewModelScope.launch {
            app.vault.access.map { it.locked }.distinctUntilChanged().collect { locked ->
                if (!locked && !::push.isInitialized) load(app)
                foreground(started)
            }
        }
    }

    private suspend fun load(app: Application) {
        try {
            val servers = withContext(Dispatchers.IO) {
                client = ServerClient(app, ::forgotten)
                client.servers()
            }
            val first = servers.find { it.id == preferences.getString("server", null) } ?: servers.firstOrNull()
            val saved = if (first == null) null else withContext(Dispatchers.IO) {
                DraftStores.of(app, first.id).load()
                cache.read(first)
            }
            if (app.vault.access.value.locked) return
            push = PushManager(app, viewModelScope, client, ::openNotification)
            select(first, servers, saved = saved)
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (_: Exception) {
            mutable.value = HubState(ready = true, problem = "This phone couldn’t unlock the saved connections.")
        }
    }

    fun select(server: Server?, servers: List<Server> = state.value.servers, notification: NotificationLink? = null, saved: SavedSessions? = null) {
        if (state.value.active != server) shares.resetPicker()
        if (computers?.server != server?.id) leaveComputers()
        state.value.incognito?.clear()
        stop()
        preferences.edit().putString("server", server?.id).apply()
        mutable.value = HubState(ready = true, servers = servers, active = server,
            pairing = server == null, last = preferences.getString("last.${server?.id}", null), link = notification,
            saved = saved, sessions = saved?.rows, keepPreviews = server == null || cache.enabled(server))
        push.select(server)
        refresh()
    }

    fun takeNotification() {
        if (foreground && ::push.isInitialized) push.takeOpened()
    }

    private fun openNotification(instance: String, path: String) {
        val server = state.value.servers.firstOrNull { it.id == instance } ?: return
        val destination = notificationTarget(path) ?: return
        if (state.value.busy || state.value.pairing || shares.active) return
        mutable.update { it.copy(link = NotificationLink(server, destination)) }
    }

    /** Opens a shortcut. Any [text] is saved in the draft of a new session first, so that nothing on screen can lose it. */
    fun openShortcut(id: String, text: String = "") {
        viewModelScope.launch {
            val server = state.first { it.ready }.active
            if (text.isNotBlank()) {
                val problem = if (server == null) "Connect to a hub, then select the text again." else addToNewDraft(server, text)
                if (problem != null) Toast.makeText(getApplication(), problem, Toast.LENGTH_LONG).show()
            }
            if (state.value.busy || state.value.pairing || shares.active) return@launch
            mutable.update { it.copy(link = ShortcutLink(id)) }
        }
    }

    private suspend fun addToNewDraft(server: Server, text: String): String? {
        val messages = drafts(server).messages
        messages.saved.filterNotNull().first()
        val unsent = messages[NEW_DRAFT] ?: Draft()
        return try {
            messages[NEW_DRAFT] = mergeShare(unsent, Draft(text))
            if (unsent.sendable) "Added below your unsent draft." else null
        } catch (error: AttachmentException) {
            error.message
        }
    }

    fun consumedLink() = mutable.update { it.copy(link = null) }

    fun opened(session: Session) {
        preferences.edit().putString("last.${state.value.active?.id}", session.key).apply()
        mutable.update { it.copy(last = session.key) }
    }

    suspend fun presented(server: Server, row: Session) {
        val before = state.value
        if (!foreground || !before.live || before.active != server || before.seen?.isNew(row) != true) return
        if (before.resolve(server, row.node, row.id) != row.copy(unseen = false)) return
        val at = client.markSeen(server, row) ?: return
        mutable.update { current ->
            if (current.active != server || current.seen == null) current
            else current.copy(seen = current.seen.acknowledge(row, at))
        }
    }

    fun drafts(server: Server) = drafts.getOrPut(server.id) {
        val app = getApplication<Application>()
        ChatDrafts(DraftStores.of(app, server.id), RecentChats.of(app, server.id) { cache.enabled(server) })
    }

    fun openPrivate(start: PrivateStart? = null) {
        val server = state.value.active ?: return
        val chat = state.value.incognito ?: PrivateChat(client, server, start ?: return, StartChoices(getApplication<Application>(), server), viewModelScope)
        mutable.update { it.copy(incognito = chat, showingPrivate = true) }
    }

    fun hidePrivate(discard: Boolean) {
        val chat = state.value.incognito ?: return
        if (discard) chat.clear() else chat.interrupt()
        mutable.update { it.copy(incognito = chat.takeUnless { discard }, showingPrivate = false) }
    }

    fun outbox(server: Server) = outboxes.getOrPut(server.id) { Outbox(getApplication<Application>().noBackupFilesDir, server.id) }

    fun launches(server: Server) = launches.getOrPut(server.id) {
        val links = getApplication<Application>().getSharedPreferences("links-${server.id}", Context.MODE_PRIVATE)
        Launches(QueueApi(client, server), links) { if (state.value.active == server) refresh() }
    }

    /** The computers of `server`, kept while it is the open hub. */
    fun computers(server: Server): ComputersModel {
        computers?.let { if (it.server == server.id) return it.model }
        leaveComputers()
        val scope = viewModelScope + SupervisorJob(viewModelScope.coroutineContext.job)
        val model = ComputersModel(ComputersApi(client, server), client.computerClocks(server), server.name, scope)
        computers = HubComputers(server.id, model, scope)
        return model
    }

    private fun leaveComputers() {
        computers?.scope?.cancel()
        computers = null
    }

    fun attached(id: Long) {
        val server = state.value.active ?: return
        preferences.edit().putLong("terminal.${server.id}", id).apply()
    }

    fun pairing(show: Boolean) {
        if (state.value.busy) return
        mutable.update { it.copy(pairing = show, problem = null) }
        if (show) stop() else refresh()
    }

    fun pair(link: String) {
        if (state.value.busy) return
        mutable.update { it.copy(busy = true, problem = null) }
        viewModelScope.launch {
            try {
                val (server, servers) = withContext(Dispatchers.IO) { client.pair(link) to client.servers() }
                push.paired(server)
                select(server, servers)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                val failure = when {
                    e is ServerError && e.status in setOf(400, 401, 403) -> "That code didn’t work. Run caudra serve pair on the hub for a fresh code."
                    !link.contains("#code=") -> "Paste the whole sign-in link, including the code."
                    else -> "Couldn’t verify this hub. Check the connection and try a fresh code."
                }
                mutable.update { it.copy(busy = false, problem = failure) }
            }
        }
    }

    fun previews(server: Server, enabled: Boolean) {
        if (state.value.active != server || state.value.keepPreviews == enabled) return
        cache.setEnabled(server, enabled)
        mutable.update { it.copy(keepPreviews = enabled, saved = null) }
        drafts(server).chats.save()
        if (enabled) refresh() else viewModelScope.launch(Dispatchers.IO) { cache.clearDisabled(server) }
    }

    fun forget(server: Server) {
        stop()
        mutable.update { it.copy(busy = true) }
        viewModelScope.launch {
            try {
                withTimeoutOrNull(3000L) { push.unsubscribeBeforeForget(server) }
                withContext(Dispatchers.IO) { client.forget(server) }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                mutable.update { it.copy(busy = false, problem = "Couldn’t remove the connection.") }
                refresh()
            }
        }
    }

    private fun forgotten(server: Server) {
        viewModelScope.launch {
            push.forget(server)
            shares.forget(server)
            profiles.update(server.id, HubProfile())
            preferences.edit().remove("last.${server.id}").remove("terminal.${server.id}").apply()
            launches(server).forget()
            launches.remove(server.id)
            if (computers?.server == server.id) leaveComputers()
            val active = state.value.active?.id == server.id
            val writer = observing.takeIf { active }
            if (active) {
                state.value.incognito?.clear()
                mutable.value = HubState()
            }
            writer?.cancelAndJoin()
            outbox(server).forget()
            outboxes.remove(server.id)
            val held = drafts(server)
            drafts.remove(server.id)
            held.clear()
            withContext(Dispatchers.IO) {
                DraftStores.forget(getApplication<Application>(), server.id)
                RecentChats.forget(getApplication<Application>(), server.id)
                cache.remove(server)
            }
            getApplication<Application>().vault.access.first { !it.locked }
            val known = client.servers()
            if (active) select(known.firstOrNull(), known)
            else mutable.update { it.copy(servers = known) }
        }
    }

    fun foreground(value: Boolean) {
        started = value
        if (!::push.isInitialized) return
        foreground = value && !getApplication<Application>().vault.access.value.locked
        if (foreground) {
            client.resumeNetwork()
            push.foreground(true)
            mutable.update { it.copy(offline = false) }
            refresh()
        } else {
            push.foreground(false)
            drafts.values.forEach { it.messages.flush() }
            state.value.incognito?.interrupt()
            pause()
            client.suspendNetwork()
        }
    }

    private fun stop() {
        state.value.incognito?.interrupt()
        pause()
        if (::client.isInitialized) client.reset()
    }

    private fun pause() {
        observing?.cancel()
        mutable.update { it.copy(live = false, overdue = false, refreshing = false) }
    }

    fun networkChanged() {
        if (!foreground || state.value.active == null || state.value.pairing) return
        stop()
        refresh()
    }

    /** Reads the sessions again. An open stream is asked for them, unless [indicate] says that somebody wants it opened anew. */
    fun refresh(indicate: Boolean = false) {
        val server = state.value.active ?: return
        if (!foreground || state.value.pairing) return
        reloads.value++
        if (!indicate && observing?.isActive == true && (client.relist(server) || state.value.updating)) return
        observing?.cancel()
        mutable.update { it.copy(live = false, overdue = false, refreshing = indicate) }
        observing = viewModelScope.launch {
            launch { reloads.collectLatest { reload(server) } }
            if (state.value.keepPreviews && state.value.saved == null) {
                val copy = withContext(Dispatchers.IO) { cache.read(server) }
                mutable.update { if (it.keepPreviews) it.copy(saved = copy, sessions = it.sessions ?: copy?.rows) else it }
            }
            val reached = MutableStateFlow<Boolean?>(null)
            launch {
                state.map { it.live }.distinctUntilChanged().collectLatest { live ->
                    if (live) return@collectLatest
                    delay(PATIENCE_MS)
                    val answered = reached.filterNotNull().first()
                    mutable.update { it.copy(offline = !answered, overdue = true, refreshing = false, sessions = it.sessions?.map(Session::unavailable)) }
                }
            }
            var revision = 0L
            client.updates(server, state.value.sessions.orEmpty()).catch { reached.value = false }.collect { feed ->
                reached.value = feed.rows != null
                val rows = feed.rows ?: return@collect mutable.update { it.copy(live = false, offline = it.offline || it.overdue) }
                if (state.value.offline) push.sync()
                mutable.update {
                    it.copy(sessions = if (feed.live || !it.overdue) rows else rows.map(Session::unavailable), offline = false, live = feed.live,
                        overdue = it.overdue && !feed.live, refreshing = it.refreshing && !feed.live)
                }
                if (feed.revision == revision) return@collect
                revision = feed.revision
                launch {
                    if (!launches(server).linkSaved(rows)) mutable.update { it.copy(problem = "Couldn’t link a session to its board card.") }
                }
                if (feed.live) drafts(server).chats.retain(rows)
                if (!state.value.keepPreviews) return@collect
                val copy = SavedSessions(System.currentTimeMillis(), rows)
                mutable.update { it.copy(saved = copy) }
                withContext(Dispatchers.IO) { cache.write(server, copy) }
            }
        }
    }

    private suspend fun reload(server: Server) = coroutineScope {
        launch {
            val previous = state.value.seen
            val seen = client.readSeen(server, previous) ?: return@launch
            mutable.update { if (it.active == server && it.seen === previous) it.copy(seen = seen) else it }
        }
        launch {
            try {
                outbox(server).load()
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                mutable.update { it.copy(problem = "Couldn’t open saved messages on this phone.") }
            }
        }
        launch {
            val last = preferences.getLong("terminal.${server.id}", -1)
            val terminal = client.runningTerminal(server, last)
            mutable.update { it.copy(terminal = terminal) }
        }
    }

    override fun onCleared() {
        shares.close()
        stop()
    }
}
