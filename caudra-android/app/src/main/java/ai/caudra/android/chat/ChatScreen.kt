package ai.caudra.android.chat

import ai.caudra.android.ActionLabel
import ai.caudra.android.Begin
import ai.caudra.android.Filter
import ai.caudra.android.SessionSwitcher
import ai.caudra.android.StepLine
import ai.caudra.android.attentionOrder
import ai.caudra.android.group
import ai.caudra.android.key
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.Session
import ai.caudra.android.notifications.FollowControl
import ai.caudra.android.notifications.PushManager
import ai.caudra.android.review.ReviewScreen
import ai.caudra.android.workspace.Destination
import ai.caudra.android.workspace.Fresh
import ai.caudra.android.workspace.Launch
import ai.caudra.android.workspace.Place
import ai.caudra.android.workspace.QueueReview
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.ArrowForward
import androidx.compose.material.icons.rounded.ArrowDownward
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.ChatBubbleOutline
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.CloudOff
import androidx.compose.material.icons.rounded.Collections
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.ListAlt
import androidx.compose.material.icons.rounded.Mic
import androidx.compose.material.icons.rounded.LockClock
import androidx.compose.material.icons.rounded.RateReview
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material.icons.rounded.VisibilityOff
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Button
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.compose.currentStateAsState
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONObject

private const val BACK = "Back"
private const val REVIEW_CHANGES = "Review changes"
private const val SEND = "Send"
private const val STOP = "Stop"
private const val DISMISS = "Dismiss"
private const val RECONNECT = "Reconnect"
private const val RECONNECT_DELAY = 5_000L
private const val CONNECTING = "Connecting…"
private const val OFFLINE = "Offline"
private const val STOPPING = "Stopping…"
private const val PLACEHOLDER = "Message Caudra"
private const val WELCOME_TITLE = "Start a new session"
private const val WELCOME_BODY = "Choose where the agent works, then send your first message."
private const val LOADING_PLACES = "Finding projects…"
private const val NO_INCOGNITO = "Couldn’t open incognito. Try again, or tap New session to choose another project."
private const val INCOGNITO_OFFLINE = "Couldn’t open incognito. Check your connection, then try again."
private const val INCOGNITO_PROJECT = "Couldn’t open incognito. Tap New session, choose a project, then tap Incognito."
private const val WORKING_KEY = "working"
private const val REPLY_PREVIEW_CHARS = 280
private val replySpaces = Regex("\\s+")
private const val COMPOSER_MAX_LINES = 8
private const val DRAFT_SEPARATOR = "\n\n"
internal val MAX_CONTENT_WIDTH = 820.dp

private class ServerLink(private val client: ServerClient, private val server: Server, private val push: PushManager) : ChatLink {
    override val machine get() = server.name
    override suspend fun beforePrompt(node: String, session: String) { push.beforePrompt(server, node, session) }
    override suspend fun fresh(path: String, body: JSONObject) = client.createWorktree(server, path, body)

    override suspend fun request(method: String, path: String, body: JSONObject?): String = client.request(server, method, path, body)

    override suspend fun socket(path: String, protocols: List<String>, listener: WebSocketListener): WebSocket =
        client.socket(server, path, protocols, listener)
}

/** Where the draft of a session that does not exist yet is kept, followed by its project if one was chosen. */
internal const val NEW_DRAFT = "new:"

internal class ChatDrafts(val messages: DraftStore, val chats: RecentChats) {
    val notes = mutableStateMapOf<String, List<PassageNote>>()
    val sides = mutableMapOf<String, SideConversation>()
    val warnings = mutableMapOf<String, String>()

    fun clear() {
        notes.clear()
        warnings.clear()
        sides.clear()
    }
}

@Composable
internal fun ChatScreen(
    client: ServerClient, server: Server, session: Session?, live: List<Session>, drafts: ChatDrafts,
    outbox: Outbox, onBack: () -> Unit, onCreated: (Session) -> Unit, open: (Session) -> Unit, openFork: (Session) -> Unit,
    destination: String?, last: String?, queue: (Place) -> Unit, push: PushManager, handoff: Launch? = null,
    presented: (suspend (Session) -> Unit)? = null,
    startPrivate: ((PrivateStart) -> Unit)? = null,
    begin: Begin? = null, begun: () -> Unit = {},
) {
    var created by rememberSaveable { mutableStateOf(handoff?.session) }
    var createdNode by rememberSaveable { mutableStateOf(handoff?.shown?.item?.place?.node ?: SELF_NODE) }
    var target by rememberSaveable { mutableStateOf(destination) }
    var branch by rememberSaveable { mutableStateOf(if (handoff?.fresh == true) "" else null) }
    var base by rememberSaveable { mutableStateOf("") }
    val listed = live.find { it.id == (session?.id ?: created) && it.node == (session?.node ?: createdNode) }
    val host = (listed ?: session)?.host
    val application = LocalContext.current.applicationContext
    val repeats by rememberSaveable { mutableStateOf(begin == Begin.Repeat) }
    val choices = remember(application, server.id) { StartChoices(application, server) }
    val controller = remember(client, server.id, session?.key, host) {
        val opening = session?.let { Opening(it.id, it.node, it.title, host) } ?: created?.let { Opening(it, createdNode, "", host) }
        ChatController(ServerLink(client, server, push), opening, outbox, target = target, recent = live.find { it.key == last },
            initialFresh = branch?.let { Fresh(it, base) }, handoff = handoff,
            side = opening?.let { drafts.sides["${it.node}/${it.id}"] } ?: SideConversation(),
            choices = if (repeats) choices.like(last) else choices, chats = drafts.chats)
    }
    DisposableEffect(controller) {
        controller.start()
        onDispose { controller.close() }
    }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    DisposableEffect(lifecycle, controller) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_STOP -> controller.pause()
                Lifecycle.Event.ON_RESUME -> controller.resume()
                else -> Unit
            }
        }
        lifecycle.addObserver(observer)
        onDispose { lifecycle.removeObserver(observer) }
    }
    val state by controller.state.collectAsStateWithLifecycle()
    LaunchedEffect(state.place, state.fresh, state.creatingTree) {
        if (state.creatingTree) target = "" else state.place?.let { target = it.key }
        branch = state.fresh?.branch
        base = state.fresh?.base.orEmpty()
    }
    if (state.pending.isNotEmpty()) {
        LaunchedEffect(controller, lifecycle) {
            lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
                controller.state.collectLatest { snapshot ->
                    if (snapshot.phase is Phase.Offline && !snapshot.phase.held) {
                        delay(RECONNECT_DELAY)
                        controller.resume()
                    }
                }
            }
        }
    }
    val current = session ?: state.sessionId?.let {
        val place = state.place
        Session(it, place?.node ?: createdNode, state.title, place?.title.orEmpty(), "", "idle", 0, place?.machine.orEmpty(), place?.root.orEmpty())
    }
    LaunchedEffect(choices, current?.key, state.controls) {
        choices.used(current?.node ?: return@LaunchedEffect, current.key, state.controls ?: return@LaunchedEffect)
    }
    val draftKey = if (handoff == null) NEW_DRAFT + destination.orEmpty() else "queue:${destination}:${handoff.shown.item.key}"
    val route = current?.key ?: draftKey
    LaunchedEffect(controller, route) {
        if (current != null) drafts.sides[route] = controller.side
        drafts.warnings.remove(route)?.let(controller::warn)
    }
    var draft by remember { mutableStateOf(drafts.messages[route] ?: Draft()) }
    val activeRoute by rememberUpdatedState(route)
    fun edit(value: Draft) {
        draft = value
        drafts.messages[activeRoute] = value
    }
    LaunchedEffect(current?.id) {
        if (session == null && current != null && created == null) {
            created = current.id
            createdNode = current.node
            drafts.messages.remove(draftKey)
            edit(draft)
            onCreated(current)
        }
    }
    val next = remember(live, route) { nextWaiting(live, route) }
    val latest = remember(live, route, current) { live.find { it.key == route } ?: current?.copy(shells = null) }
    var reviewing by rememberSaveable(session?.id) { mutableStateOf(false) }
    var browsing by rememberSaveable(session?.id) { mutableStateOf(false) }
    var switching by remember(route) { mutableStateOf(false) }
    LaunchedEffect(state.returned) {
        val returned = state.returned ?: return@LaunchedEffect
        val text = listOf(returned.text, draft.text).filter(String::isNotBlank).joinToString(DRAFT_SEPARATOR)
        edit(Draft(text, returned.files + draft.files))
        controller.takeReturned()
    }
    val back = { if (state.source == null || !state.sending) onBack() }
    BackHandler(enabled = !reviewing && !browsing, onBack = back)
    val privateTarget = state.place?.takeIf { startPrivate != null && state.sessionId == null && state.fresh == null && state.phase == Phase.Ready }
    var supported by remember(privateTarget?.key) { mutableStateOf<PrivateAccess?>(null) }
    fun leave(reason: String) {
        Toast.makeText(application, reason, Toast.LENGTH_LONG).show()
        onBack()
    }
    LaunchedEffect(privateTarget?.key) {
        if (privateTarget == null) return@LaunchedEffect
        val access = privateAccess(client, server, privateTarget)
        supported = access
        if (begin != Begin.Incognito) return@LaunchedEffect
        if (access == null) return@LaunchedEffect leave(NO_INCOGNITO)
        begun()
        startPrivate?.invoke(PrivateStart(privateTarget, access, controller.models))
    }
    if (begin == Begin.Incognito) {
        LaunchedEffect(state.phase, state.place) {
            when {
                state.phase is Phase.Offline -> leave(INCOGNITO_OFFLINE)
                state.phase == Phase.Ready && state.place == null -> leave(INCOGNITO_PROJECT)
            }
        }
        OpeningIncognito()
        return
    }
    var image by remember(route) { mutableStateOf<String?>(null) }
    val showImage = remember(route) { { path: String -> image = path } }
    val canSwitch = current != null && !state.sending && state.source == null && live.any { it.key != route }
    if (switching && canSwitch) SessionSwitcher(live, route, { switching = false }) {
        switching = false
        open(it)
    }
    val images = remember(client, server.id, latest?.key, latest?.host) {
        latest?.let { ToolImages(client, server, it.host ?: it.node, it.id) }
    }
    val diagrams = rememberDiagrams(route)
    val positions = remember(application, server.id) { ReadPositions(application, server) }
    val artifacts = remember(client, server.id, latest?.key, latest?.host) {
        latest?.let { Artifacts(client, server, it.host ?: it.node, it.id) }
    }
    CompositionLocalProvider(
        LocalChatImage provides showImage.takeIf { latest != null }, LocalToolImages provides images,
        LocalDiagrams provides diagrams, LocalArtifacts provides artifacts,
    ) {
        Chat(
            state = if (state.progress == null && listed?.status == "working") state.copy(progress = listed.progress) else state,
            draft = draft,
            onDraft = ::edit,
            notes = drafts.notes[route].orEmpty(),
            onNotes = { if (it.isEmpty()) drafts.notes.remove(route) else drafts.notes[route] = it },
            controller = controller,
            project = session?.project,
            onBack = back,
            queue = queue,
            handoff = handoff,
            startPrivate = supported?.let { access -> startPrivate?.let { start -> { place -> start(PrivateStart(place, access, controller.models)) } } },
            onReview = current?.let { { reviewing = true } },
            onArtifacts = { browsing = true },
            onNext = next?.let { { open(it) } },
            onFork = { fork ->
                latest?.let { from ->
                    val row = Session(fork.id, from.node, fork.title, from.project, "", "idle", 0, from.machine, from.cwd, host = from.host)
                    fork.draft?.let { drafts.messages[row.key] = it }
                    fork.warning?.let { drafts.warnings[row.key] = it }
                    openFork(row)
                }
            },
            onSwitch = if (canSwitch) ({ switching = true }) else null,
            session = latest,
            positions = positions,
            files = remember(client, server, latest?.key, latest?.cwd) { ComposerFiles(client, server, latest) },
            presented = presented.takeIf { listed != null && !reviewing && !browsing && !switching && image == null },
            typing = begun.takeIf { begin != null },
            follow = { if (latest != null && state.phase == Phase.Ready) FollowControl(latest) },
        )
        if (latest != null) image?.let { path ->
            ChatImage(path, { loadImage(client, server, latest, path) }) { image = null }
        }
        if (browsing && latest != null) ArtifactsScreen(
            state.entries, state.history, controller::earlier, { path, limit -> readProjectFile(client, server, latest, path, limit) },
        ) { browsing = false }
    }
    if (reviewing && latest != null) {
        Box(Modifier.fillMaxSize()) {
            BackHandler { reviewing = false }
            ReviewScreen(
                client,
                server,
                latest,
                onBack = { reviewing = false },
                addToDraft = { text ->
                    edit(draft.copy(text = if (draft.text.isBlank()) text else draft.text.trimEnd() + DRAFT_SEPARATOR + text))
                    reviewing = false
                },
            )
        }
    }
}

internal fun nextWaiting(live: List<Session>, route: String): Session? = live.asSequence()
    .filter { it.group == Filter.Waiting && it.key != route }.minWithOrNull(attentionOrder)

@Composable
internal fun Chat(
    state: ChatState,
    draft: Draft,
    onDraft: (Draft) -> Unit,
    notes: List<PassageNote>,
    onNotes: (List<PassageNote>) -> Unit,
    controller: ChatController,
    project: String?,
    onBack: () -> Unit,
    queue: (Place) -> Unit,
    handoff: Launch?,
    startPrivate: ((Place) -> Unit)?,
    onReview: (() -> Unit)?,
    onNext: (() -> Unit)?,
    onSwitch: (() -> Unit)?,
    session: Session?,
    presented: (suspend (Session) -> Unit)?,
    positions: ReadPositions? = null,
    files: ComposerFiles? = null,
    onArtifacts: () -> Unit = {},
    onFork: (Fork) -> Unit = {},
    typing: (() -> Unit)? = null,
    follow: @Composable () -> Unit,
) {
    Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
        Column(
            Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal)),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            val list = rememberLazyListState()
            val children by controller.children.state.collectAsStateWithLifecycle()
            var inspection by remember(controller) { mutableStateOf<AgentInspection?>(null) }
            val agents = remember(children, state.sessionId, controller) {
                Delegations(children, state.sessionId) { child -> inspection = AgentInspection(child, list) }
            }
            val work = remember(children, state, session?.id, session?.shells) {
                runningWork(state, session, children)
            }
            var showingWork by remember(controller, state.sessionId, state.phase, state.source) { mutableStateOf(false) }
            if (showingWork) RunningSheet(work, state.asks, inspect = { child ->
                showingWork = false
                agents.open(child)
            }, read = { ref, owner ->
                controller.output(ref, owner?.let { expected -> children.single { it.ref == expected } })
            }, close = { showingWork = false })
            inspection?.let { opened ->
                AgentInspector(opened, children, state, controller) {
                    opened.restore(list, state.entries)
                    inspection = null
                }
            }
            val ask = state.asks.firstOrNull()?.takeIf { state.phase == Phase.Ready }
            val held = (state.phase as? Phase.Offline)?.takeIf { it.held }
            var searching by remember(state.sessionId, ask) { mutableStateOf(false) }
            val find = remember(state.sessionId) { ConversationFind() }
            val canSearch = ask == null && state.entries.isNotEmpty() && state.source == null
            var passages by remember(state.sessionId) { mutableStateOf<List<PassageSource>?>(null) }
            val context = LocalContext.current
            val composer = remember { FocusRequester() }
            fun insert(text: String): Boolean {
                val combined = if (draft.text.isEmpty()) text else draft.text + DRAFT_SEPARATOR + text
                val problem = attachmentError(combined, draft.files)
                if (problem != null) {
                    Toast.makeText(context, problem, Toast.LENGTH_LONG).show()
                    return false
                }
                onDraft(draft.copy(text = combined))
                searching = false
                return true
            }
            fun quote(text: String) {
                val typing = !searching && state.source == null && held == null
                if (insert(text) && typing) composer.requestFocus()
            }
            if (ask == null && !state.sending) passages?.let { sources ->
                PassageSheet(sources, notes, onNotes, compose = {
                    if (insert(compileReview(notes))) {
                        onNotes(emptyList())
                        passages = null
                    }
                }, close = { passages = null })
            }
            var changing by remember(state.sessionId) { mutableStateOf<Pair<Entry, RowChange>?>(null) }
            fun said(text: String) = Toast.makeText(context, text, Toast.LENGTH_SHORT).show()
            val shown by rememberUpdatedState(state)
            val choose by rememberUpdatedState { entry: Entry, change: RowChange ->
                when (change) {
                    RowChange.Edit, RowChange.Revert -> changing = entry to change
                    RowChange.Retry -> controller.retryPrompt(entry)
                    RowChange.ForkBefore, RowChange.Fork -> controller.fork(entry, onFork)
                    RowChange.Undo -> controller.undoRevert(::said)
                }
            }
            val changes = remember(controller) { RowChanges({ shown.rowChanges(it) }) { entry, change -> choose(entry, change) } }
            changing?.let { (entry, change) ->
                val enabled = change in state.rowChanges(entry)
                val close = { changing = null }
                if (change == RowChange.Edit) EditPromptDialog(enabled, { controller.editPrompt(entry, draft, onDraft) }, close)
                else RevertDialog(entry, UNREVERT_FEATURE in state.features, enabled, { controller.revert(entry, it, ::said) }, close)
            }
            val subtitle = if (session?.status == "failed" && !state.running) "Turn failed" else project ?: state.place?.context
            val collected = remember(state.entries, state.history) { state.history != null || state.entries.any { it.media.isNotEmpty() } }
            Header(state, subtitle, if (searching) ({ searching = false }) else onBack, onReview, onArtifacts.takeIf { collected },
                if (canSearch) ({ searching = !searching }) else null, onSwitch, follow)
            if (searching && canSearch) ConversationSearch(state, find, list, close = { searching = false }, earlier = controller::earlier)
            val controls = state.controls ?: state.start?.takeIf { state.sessionId == null }
            var settings by remember { mutableStateOf(false) }
            val side = controller.side
            val showSide = state.sessionId != null && (side.supported || side.exchanges.isNotEmpty() || side.draft.isNotEmpty())
            val reading = rememberReadingStart(state, session, list, positions, searching)
            if (reading.ready && presented != null && session?.unseen == true && inspection == null && !showingWork && !searching && !settings && !side.open && passages == null) {
                VisibleResult(session, state, list) { row ->
                    state.resultKey(row)?.let { positions?.record(row, it) }
                    presented(row)
                }
            }
            val planWaits = session?.blocker == PLAN_BLOCKER && !state.running
            var chosen by rememberSaveable { mutableStateOf<String?>(null) }
            if (typing != null && (state.place != null || state.phase != Phase.Connecting)) {
                TypeAtOnce(composer, typing)
            }
            if (side.open && side.about == null) {
                SideSheet(side, state, controller::askSide, controller::stopSide, controller::output, controller::reconnect, ::insert, planWaits = planWaits)
            }
            val next = onNext.takeIf { state.phase == Phase.Ready && ask == null && !state.sending && session?.blocker == null }
            if (!searching && (controls != null || next != null || showSide || work.count > 0)) {
                ChatActions(controls, (if (state.sessionId == null) controls?.startSummary else controls?.summary).orEmpty(), { settings = true }, work.count, { showingWork = true }, next, side.takeIf { showSide }, (ask as? QuestionAsk)?.let(controller::formFor))
                if (controls != null && settings) ControlsSheet(controls, state, { settings = false }, controller::configure, session)
            }
            if (ask != null) {
                Box(Modifier.weight(1f).widthIn(max = MAX_CONTENT_WIDTH).windowInsetsPadding(WindowInsets.ime.union(WindowInsets.navigationBars)).padding(12.dp)) {
                    AskPanel(ask, state.asks.size, controller)
                }
            } else Box(Modifier.weight(1f).widthIn(max = MAX_CONTENT_WIDTH).fillMaxWidth()) {
                when {
                    state.source != null && handoff != null -> QueueReview(state, controller, handoff)
                    state.sessionId == null && state.entries.isEmpty() -> Welcome(state, controller, queue, startPrivate)
                    state.entries.isEmpty() && state.phase == Phase.Connecting -> Centered { CircularProgressIndicator() }
                    state.entries.isEmpty() && held != null -> HeldSession(held.reason, controller::reconnect)
                    state.entries.isEmpty() && state.phase is Phase.Offline -> Centered { Text("Reconnect to load this conversation.") }
                    state.entries.isEmpty() && state.history == null && !state.running -> Centered { Text("Send a message to get started.") }
                    else -> CompositionLocalProvider(LocalDelegations provides agents) {
                        Conversation(state, list, searching, controller::earlier, ::quote, { passages = it }, find, reading.marker, waitActions(state, controller), changes, controller::output)
                    }
                }
            }
            if (ask == null) Column(
                Modifier
                    .widthIn(max = MAX_CONTENT_WIDTH)
                    .fillMaxWidth()
                    .windowInsetsPadding(WindowInsets.ime.union(WindowInsets.navigationBars))
                    .padding(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 12.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                (state.phase as? Phase.Offline)?.takeUnless { it.held && state.entries.isEmpty() }?.let {
                    val reason = when {
                        it.held || it.reason == CONFIG_TIMEOUT || !state.queueReady || state.sessionId == null -> it.reason
                        state.held.isNotEmpty() -> "Messages stay on this phone until this chat reconnects."
                        else -> "Queue messages to send when this chat reconnects."
                    }
                    Offline(reason, it.held, controller::reconnect)
                }
                if (state.held.isNotEmpty()) PendingMessages(state, controller)
                if (!searching) FlowRow {
                    state.owner?.let { PromptQueue(it, state.controls?.option(MODE_OPTION)?.current, controller) }
                    if (state.canUndoRevert && state.entries.none { it.anchor() != null }) TextButton({ controller.undoRevert(::said) }) {
                        ActionLabel(RowChange.Undo.icon, RowChange.Undo.label)
                    }
                    if (notes.isNotEmpty()) TextButton({ passages = emptyList() }, enabled = !state.sending) {
                        Text(noteCount(notes.size))
                    }
                }
                state.notice?.let { Notice(it, controller::dismissNotice) }
                if (planWaits && chosen != state.planTurn && !searching && state.phase == Phase.Ready && state.implementsPlans) {
                    PlanReady(
                        state.canImplementPlan,
                        implement = { clear ->
                            val turn = state.planTurn
                            controller.implementPlan(clear) { fresh -> if (fresh == null) chosen = turn else onFork(fresh) }
                        },
                        refine = {
                            chosen = state.planTurn
                            composer.requestFocus()
                        },
                        ask = if (side.supported) ({ side.show(plan = true) }) else null,
                    )
                }
                if (state.source == null && !searching && held == null) key(state.sessionId ?: state.place?.key) {
                    Composer(
                        draft = draft,
                        onDraft = onDraft,
                        state = state,
                        files = files,
                        side = side,
                        onSend = {
                            if (controller.send(draft.text, draft.files) { onDraft(Draft()) } && sideCommand(draft.text) == null) list.requestScrollToItem(0)
                        },
                        onQueue = { controller.enqueue(draft.text) { onDraft(Draft()) } },
                        onStop = controller::stop,
                        focus = composer,
                    )
                }
            }
        }
    }
}

@Composable
private fun ChatActions(controls: ChatControls?, summary: String, configure: () -> Unit, count: Int, running: () -> Unit, next: (() -> Unit)?, side: SideConversation?, form: SideForm?) {
    BoxWithConstraints(Modifier.fillMaxWidth().padding(horizontal = 12.dp)) {
        val width = maxWidth / LocalDensity.current.fontScale
        val compact = count > 0 && width < (if (next == null) 420.dp else 520.dp)
        Row(verticalAlignment = Alignment.CenterVertically) {
            if (controls != null) {
                ControlsButton(controls, summary, configure, Modifier.weight(1f, fill = false), compact)
            }
            if (count > 0) RunningButton(count, width < 280.dp, running)
            if (next != null) {
                if (compact) IconButton(next) { Icon(Icons.AutoMirrored.Rounded.ArrowForward, "Next waiting") }
                else TextButton(next) { Text("Next waiting") }
            }
            if (side != null) SideButton(side, form)
        }
    }
}

internal fun ChatState.resultKey(row: Session): String? {
    if (sessionId != row.id || !row.unseen || !row.hasReply || phase != Phase.Ready || running || sending ||
        asks.isNotEmpty() || source != null || pending.isNotEmpty()) return null
    val message = entries.lastOrNull { it is Message && it.role != Role.Thought } as? Message ?: return null
    if (message.role != Role.Agent) return null
    val line = message.text.lineSequence().map { it.trimStart('#', '>').trim() }.firstOrNull { it.isNotBlank() } ?: return null
    val end = line.offsetByCodePoints(0, minOf(REPLY_PREVIEW_CHARS, line.codePointCount(0, line.length)))
    return message.key.takeIf { line.substring(0, end).replace(replySpaces, " ").trim() == row.preview }
}

@Composable
internal fun VisibleResult(row: Session, state: ChatState, list: LazyListState, presented: suspend (Session) -> Unit) {
    val lifecycle by LocalLifecycleOwner.current.lifecycle.currentStateAsState()
    if (lifecycle != Lifecycle.State.RESUMED || !LocalWindowInfo.current.isWindowFocused) return
    val key = state.resultKey(row) ?: return
    LaunchedEffect(row, list, key) {
        snapshotFlow {
            val layout = list.layoutInfo
            !list.isScrollInProgress && !list.canScrollBackward && layout.visibleItemsInfo.any {
                it.key == key && it.offset < layout.viewportEndOffset && it.offset + it.size > 0
            }
        }.collectLatest { visible ->
            if (visible) {
                withFrameNanos { }
                presented(row)
            }
        }
    }
}

@Composable
private fun Header(state: ChatState, place: String?, onBack: () -> Unit, onReview: (() -> Unit)?, onArtifacts: (() -> Unit)?, onSearch: (() -> Unit)?, onSwitch: (() -> Unit)?, follow: @Composable () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val status = when {
        state.phase == Phase.Connecting -> CONNECTING
        state.phase is Phase.Offline -> if (state.phase.held) "In use" else OFFLINE
        state.stopping -> STOPPING
        else -> place.orEmpty()
    }
    Row(
        Modifier
            .fillMaxWidth()
            .windowInsetsPadding(WindowInsets.statusBars)
            .padding(start = 4.dp, end = 8.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IconButton(onBack) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, BACK) }
        val switch = if (onSwitch == null) Modifier else Modifier.clickable(onClickLabel = "Switch session", onClick = onSwitch)
        Column(Modifier.weight(1f).then(switch).heightIn(min = 48.dp).padding(start = 4.dp), verticalArrangement = Arrangement.Center) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(previewText(state.title), Modifier.weight(1f, fill = false), style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                if (onSwitch != null) Icon(Icons.Rounded.ExpandMore, null, Modifier.size(20.dp))
            }
            if (status.isNotEmpty()) {
                Text(
                    status,
                    style = MaterialTheme.typography.bodySmall,
                    color = if (state.running || state.phase == Phase.Connecting) colors.primary else colors.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        follow()
        onSearch?.let { IconButton(it) { Icon(Icons.Rounded.Search, "Find in chat") } }
        onArtifacts?.let { IconButton(it) { Icon(Icons.Rounded.Collections, ARTIFACTS) } }
        onReview?.let { IconButton(it) { Icon(Icons.Rounded.RateReview, REVIEW_CHANGES) } }
    }
}

@Composable
internal fun Conversation(
    state: ChatState, list: LazyListState, searching: Boolean, earlier: () -> Unit,
    cite: (String) -> Unit, review: (List<PassageSource>) -> Unit,
    find: ConversationFind? = null, marker: ReadingStart? = null, actions: WaitActions? = null, changes: RowChanges? = null,
    read: suspend (OutputRef) -> List<OutputSection>,
) {
    val newest = state.entries.lastOrNull()?.key
    val start = rememberStreamStart(newest, state.entries.size, state.running && state.phase == Phase.Ready)
    ConversationList(list, state.running, jump = jumpLabel(list, state), working = {
        val steps = state.progress?.active
        if (steps != null && !state.stopping && state.phase == Phase.Ready) StepLine(steps, lastingPrefill(state.prefill), state.wait, actions)
        else Working(state.stopping, state.prefill, state.wait, actions)
    }) {
        items(state.entries.asReversed(), key = { it.key }, contentType = { it::class }) {
            val streaming = state.running && it.key == newest
            Column {
                if (marker?.key == it.key) ReadingDivider(marker.label)
                EntryRow(it, read, !state.sending, cite, review, streaming = streaming, start = if (streaming) start else null,
                    find = find?.highlight(it.key), changes = changes)
            }
        }
        val history = state.history
        if (!searching && history != null && state.phase == Phase.Ready) item(key = "history:${history.cursor}") {
            Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                EarlierMessages(history, earlier)
            }
        }
    }
}

@Composable
internal fun ConversationList(list: LazyListState, running: Boolean, working: @Composable () -> Unit, jump: String? = null, content: LazyListScope.() -> Unit) {
    val scope = rememberCoroutineScope()
    Box(Modifier.fillMaxSize()) {
        val sticky = remember(list) { StickyPlace(StickyViewport(list)) }
        val ran = remember(list) { booleanArrayOf(running) }
        SideEffect {
            if (ran[0] && !running && list.firstVisibleItemIndex == 0 && list.canScrollBackward) list.requestScrollToItem(0)
            ran[0] = running
        }
        CompositionLocalProvider(LocalStickyPlace provides sticky) {
            LazyColumn(
                Modifier.fillMaxSize().nestedScroll(rememberFollowAgain(list, running)).then(sticky.viewport).onPlaced { sticky.viewport.coordinates = it }
                    .onGloballyPositioned { sticky.viewport.settle() },
                state = list,
                reverseLayout = true,
                contentPadding = PaddingValues(start = 20.dp, end = 20.dp, top = 16.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                item(key = WORKING_KEY) {
                    if (running) Box(Modifier.padding(bottom = 16.dp)) { working() }
                    else Spacer(Modifier.height(2.dp))
                }
                content()
            }
        }
        if (list.canScrollBackward) {
            val latest: () -> Unit = { scope.launch { list.scrollToItem(0) } }
            val position = Modifier.align(Alignment.BottomEnd).padding(12.dp)
            if (jump == null) FilledTonalIconButton(latest, position) { Icon(Icons.Rounded.ArrowDownward, "Jump to latest") }
            else Surface(latest, position.semantics { stateDescription = jump }, shape = RoundedCornerShape(24.dp),
                color = MaterialTheme.colorScheme.secondaryContainer) {
                Row(Modifier.heightIn(min = 48.dp).padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                    Icon(Icons.Rounded.ArrowDownward, "Jump to latest")
                    Text(jump, Modifier.padding(start = 4.dp), style = MaterialTheme.typography.labelLarge)
                }
            }
        }
    }
}

@Composable
private fun Welcome(state: ChatState, controller: ChatController, queue: (Place) -> Unit, startPrivate: ((Place) -> Unit)?) {
    val colors = MaterialTheme.colorScheme
    Centered {
        Column(
            Modifier.verticalScroll(rememberScrollState()).padding(horizontal = 32.dp, vertical = 16.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Surface(shape = RoundedCornerShape(20.dp), color = colors.primaryContainer) {
                Icon(Icons.Rounded.ChatBubbleOutline, null, Modifier.padding(16.dp).size(28.dp), tint = colors.onPrimaryContainer)
            }
            Text(WELCOME_TITLE, style = MaterialTheme.typography.headlineSmall, textAlign = TextAlign.Center)
            Text(WELCOME_BODY, style = MaterialTheme.typography.bodyMedium, color = colors.onSurfaceVariant, textAlign = TextAlign.Center)
            Spacer(Modifier.size(4.dp))
            if (state.places.isEmpty() && state.phase == Phase.Connecting) {
                Text(LOADING_PLACES, style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
            }
            Destination(state, controller)
            FlowRow(horizontalArrangement = Arrangement.Center) {
                if (state.place != null) TextButton({ queue(state.place) }, enabled = state.canSend) {
                    Icon(Icons.Rounded.ListAlt, null, Modifier.size(18.dp))
                    Text("Board", Modifier.padding(start = 8.dp))
                }
                if (state.place != null && startPrivate != null) TextButton({ startPrivate(state.place) }, enabled = state.canSend) {
                    Icon(Icons.Rounded.VisibilityOff, null, Modifier.size(18.dp))
                    Text("Incognito", Modifier.padding(start = 8.dp))
                }
            }
            TextButton(controller::create, enabled = state.canSend) { Text("Create without sending") }
        }
    }
}

/** Opens the keyboard on [field] once the window has focus. Before that, Android ignores the request. */
@Composable
internal fun TypeAtOnce(field: FocusRequester, done: () -> Unit = {}) {
    val window = LocalWindowInfo.current
    LaunchedEffect(field) {
        snapshotFlow { window.isWindowFocused }.first { it }
        field.requestFocus()
        done()
    }
}

@Composable
private fun OpeningIncognito() = Surface(Modifier.fillMaxSize()) {
    Centered {
        Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(16.dp)) {
            CircularProgressIndicator()
            Text("Opening incognito…")
        }
    }
}

@Composable
private fun Centered(content: @Composable () -> Unit) {
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { content() }
}

@Composable
private fun HeldSession(reason: String, reconnect: () -> Unit) {
    Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(28.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp, Alignment.CenterVertically), horizontalAlignment = Alignment.CenterHorizontally) {
        Icon(Icons.Rounded.LockClock, null, Modifier.size(36.dp), tint = MaterialTheme.colorScheme.primary)
        Text("Session in use", style = MaterialTheme.typography.titleLarge)
        Text(reason, Modifier.widthIn(max = 380.dp), textAlign = TextAlign.Center, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Button(reconnect) { Text(RECONNECT) }
    }
}

@Composable
private fun Offline(reason: String, held: Boolean, reconnect: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Surface(shape = RoundedCornerShape(18.dp), color = colors.surfaceContainerHigh) {
        Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 6.dp, top = 6.dp, bottom = 6.dp), verticalAlignment = Alignment.CenterVertically) {
            Icon(if (held) Icons.Rounded.LockClock else Icons.Rounded.CloudOff, null, Modifier.size(20.dp), tint = colors.onSurfaceVariant)
            Text(reason, Modifier.weight(1f).padding(horizontal = 12.dp), style = MaterialTheme.typography.bodyMedium)
            TextButton(reconnect) { Text(RECONNECT) }
        }
    }
}

@Composable
internal fun Notice(text: String, dismiss: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Surface(shape = RoundedCornerShape(18.dp), color = colors.errorContainer) {
        Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(text, Modifier.weight(1f).padding(vertical = 12.dp), style = MaterialTheme.typography.bodyMedium, color = colors.onErrorContainer)
            IconButton(dismiss) { Icon(Icons.Rounded.Close, DISMISS, tint = colors.onErrorContainer) }
        }
    }
}

@Composable
internal fun ComposerInput(
    text: String, edit: (String) -> Unit, placeholder: String, readOnly: Boolean, modifier: Modifier, maxLines: Int = COMPOSER_MAX_LINES,
    fieldModifier: Modifier = Modifier,
) = ComposerInput(rememberComposerField(text, edit), placeholder, readOnly, modifier, maxLines, fieldModifier)

@Composable
private fun ComposerInput(
    field: ComposerField, placeholder: String, readOnly: Boolean, modifier: Modifier, maxLines: Int = COMPOSER_MAX_LINES,
    fieldModifier: Modifier = Modifier,
) {
    val colors = MaterialTheme.colorScheme
    Box(modifier.padding(horizontal = 8.dp, vertical = 12.dp)) {
        BasicTextField(
            value = field.value,
            onValueChange = field.edit,
            readOnly = readOnly,
            modifier = fieldModifier.fillMaxWidth(),
            textStyle = MaterialTheme.typography.bodyLarge.copy(color = colors.onSurface),
            cursorBrush = SolidColor(colors.primary),
            maxLines = maxLines,
            keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
        )
        if (field.value.text.isEmpty()) Text(placeholder, style = MaterialTheme.typography.bodyLarge, color = colors.onSurfaceVariant)
    }
}

@Composable
internal fun Composer(
    draft: Draft, onDraft: (Draft) -> Unit, state: ChatState, files: ComposerFiles?, side: SideConversation,
    onSend: () -> Unit, onQueue: () -> Unit, onStop: () -> Unit, focus: FocusRequester = remember { FocusRequester() },
) {
    val colors = MaterialTheme.colorScheme
    var loading by remember { mutableStateOf(false) }
    var problem by remember { mutableStateOf<String?>(null) }
    val field = rememberComposerField(draft.text) { onDraft(draft.copy(text = it)) }
    val dictate = rememberDictation({ problem = it }) { onDraft(draft.copy(text = listOf(draft.text, it).filter(String::isNotBlank).joinToString(" "))) }
    problem?.let { Notice(it) { problem = null } }
    if (draft.files.isNotEmpty()) AttachmentStrip(draft.files, enabled = !state.sending) { onDraft(draft.copy(files = draft.files - it)) }
    if (!loading && !state.sending && state.phase == Phase.Ready && field.focused) {
        ComposerSuggestions(field, state, files, side, draft.files.isNotEmpty())
    }
    Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(28.dp), color = colors.surfaceContainerHigh) {
        Row(Modifier.padding(6.dp), verticalAlignment = Alignment.Bottom) {
            AttachmentPicker(draft, state.attachments, !state.sending, loading, { loading = it }, onDraft, { problem = it })
            ComposerInput(field, PLACEHOLDER, state.sending, Modifier.weight(1f), fieldModifier = field.focusModifier.focusRequester(focus))
            val empty = !draft.sendable && !loading && !state.sending && (state.sessionId != null || state.place != null)
            if (dictate != null && empty && (!state.running || state.canQueue)) IconButton(dictate) { Icon(Icons.Rounded.Mic, "Dictate") }
            when {
                sideCommand(draft.text) != null && !state.sending -> {
                    FilledIconButton(onClick = onSend, enabled = !loading) { Icon(Icons.Rounded.ChatBubbleOutline, "Ask on the side") }
                    if (state.running) FilledTonalIconButton(onClick = onStop, enabled = !state.stopping) { Icon(Icons.Rounded.Stop, STOP) }
                }
                state.running -> {
                    if (state.canQueue && draft.text.isNotBlank() && draft.files.isEmpty() && !loading) {
                        FilledIconButton(onClick = onQueue) { Icon(Icons.Rounded.ListAlt, "Queue next") }
                    }
                    FilledTonalIconButton(onClick = onStop, enabled = !state.stopping) { Icon(Icons.Rounded.Stop, STOP) }
                }
                state.sending -> Box(Modifier.size(48.dp), contentAlignment = Alignment.Center) {
                    CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                }
                dictate == null || !empty -> FilledIconButton(onClick = onSend, enabled = state.canCompose && draft.sendable && !loading) {
                    if (state.phase is Phase.Offline || state.pending.isNotEmpty()) Icon(Icons.Rounded.CloudOff, "Queue message")
                    else Icon(Icons.Rounded.ArrowUpward, SEND)
                }
            }
        }
    }
}
