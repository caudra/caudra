package ai.caudra.android.chat

import ai.caudra.android.TodoProgress
import ai.caudra.android.network.ServerError
import ai.caudra.android.network.Session
import ai.caudra.android.workspace.Fresh
import ai.caudra.android.workspace.Handoff
import ai.caudra.android.workspace.Launch
import ai.caudra.android.workspace.Place
import ai.caudra.android.workspace.available
import ai.caudra.android.workspace.catalog
import ai.caudra.android.workspace.freshPath
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.SendChannel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.coroutines.yield
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONArray
import org.json.JSONObject

private const val GET = "GET"
private const val POST = "POST"
private const val NORMAL_CLOSURE = 1000
private const val TOO_BIG_CLOSURE = 1009
private const val UNAUTHORIZED = 401
private const val MAX_BATCH = 200
private const val NEW_TITLE = "New session"
private const val CONNECTION_CLOSED = "The connection to the server closed."
private const val FRAME_TOO_BIG = "The server had an update too large to send."
private const val SOCKET_REFUSED = "The server refused the chat connection. Sign in to this server again."
private const val UNKNOWN_FAILURE = "Something went wrong."
private const val SESSION_GONE = "This session was closed because its worktree was removed."
private const val HOST_ENDED = "The process running this session ended. Reconnect to load it again."
private const val NO_PLACE = "Choose a project to start in."
private const val NO_PROJECTS = "This server lists no project to start a session in."
private const val MOVED = "This checkout changed or is no longer available. Choose where to start again."
private const val UNCERTAIN = "The worktree may have been created. Check the list and choose a checkout before trying again."
private const val ANSWER_NOT_SENT = "The answer did not reach the server."
private const val OUTBOX_ERROR = "Couldn’t update saved messages. Check this phone’s storage and reconnect."
private const val STOP_FAILED = "stop-failed"
private const val PROMPT_RETRY = "promptRetry"
private const val SESSION_IN_USE = -32001
private const val PAGE_TIMEOUT_MS = 30_000L
private const val CONFIG_TIMEOUT_MS = 30_000L
private const val STEER_TIMEOUT = "The server didn’t answer. The request may still be waiting."
internal const val CONFIG_TIMEOUT = "The hub didn't confirm the change. Reconnect to check the session settings."
private const val REWRITE_TIMEOUT_MS = 120_000L
private const val FOLLOW_TIMEOUT_MS = 1_500L
private const val REWRITE_UNKNOWN = "The hub didn't confirm the change. Check this chat and the session list before you try again."
private const val ATTACHMENTS_LOST = "Some attachments of this prompt couldn’t be restored. Attach them again."
private const val UNDONE = "Undid the last revert."
private const val HISTORY_CHANGED = "The conversation changed. Reconnect to load it again."
private const val CHECK_PERMISSIONS = "Check this session’s permissions before sending."
private const val HOLDER_TIMEOUT_MS = 2_000L
private const val HELD = "The hub couldn't open this session while it was in use. If you have it open in a terminal, close it there, then reconnect."
private const val TRANSFERABLE = "Close this session in the terminal, or use the web app to move it to the hub. Then reconnect here."

interface ChatLink {
    val machine: String get() = ""
    suspend fun beforePrompt(node: String, session: String) = Unit
    suspend fun fresh(path: String, body: JSONObject): String
    suspend fun request(method: String, path: String, body: JSONObject? = null): String
    suspend fun socket(path: String, protocols: List<String>, listener: WebSocketListener): WebSocket
}

internal data class Opening(val id: String, val node: String, val title: String, val host: String? = null)

internal sealed interface Phase {
    data object Connecting : Phase
    data object Ready : Phase
    data class Offline(val reason: String, val held: Boolean = false) : Phase
}

internal data class ChatState(
    val phase: Phase = Phase.Connecting,
    val sessionId: String? = null,
    val title: String = NEW_TITLE,
    val entries: List<Entry> = emptyList(),
    val history: History? = null,
    val running: Boolean = false,
    val stopping: Boolean = false,
    val sending: Boolean = false,
    val asks: List<Ask> = emptyList(),
    val notice: String? = null,
    val places: List<Place> = emptyList(),
    val place: Place? = null,
    val fresh: Fresh? = null,
    val creatingTree: Boolean = false,
    val source: Handoff? = null,
    val changedSource: Handoff? = null,
    val returned: Draft? = null,
    val attachments: AttachmentSupport = AttachmentSupport(),
    val controls: ChatControls? = null,
    val start: ChatControls? = null,
    val configuring: Boolean = false,
    val pending: List<PendingPrompt> = emptyList(),
    val inFlight: String? = null,
    val queueReady: Boolean = false,
    val retrySafe: Boolean = false,
    val owner: OwnerQueue? = null,
    val progress: TodoProgress? = null,
    val prefill: Prefill? = null,
    val wait: RequestWait? = null,
    val features: List<String> = emptyList(),
    val pendingRevert: Boolean = false,
) {
    val canQueue get() = phase == Phase.Ready && running && !stopping && !sending && !configuring &&
        asks.isEmpty() && held.isEmpty() && owner?.features?.contains("queue/messageId") == true
    val canSend: Boolean
        get() = phase == Phase.Ready && !running && !sending && !configuring && asks.isEmpty() && (sessionId != null || place != null)
    val canCompose: Boolean
        get() = queueReady && inFlight == null && (canSend || (phase is Phase.Offline && !phase.held && sessionId != null && !sending))
    val held get() = pending.filterNot { it.messageId == inFlight }

    fun canConfigure(option: String): Boolean {
        if (phase != Phase.Ready || configuring || sending) return false
        if (sessionId == null) return start != null
        if (stopping || (inFlight != null && !running)) return false
        return option == MODEL_OPTION || option == EFFORT_OPTION || canSend
    }
}

private sealed interface Frame {
    data class Message(val json: JSONObject) : Frame
    data class Ended(val reason: String) : Frame
}

private class FrameListener(private val frames: SendChannel<Frame>) : WebSocketListener() {
    override fun onMessage(webSocket: WebSocket, text: String) {
        parseFrame(text)?.let { frames.trySend(Frame.Message(it)) }
    }

    override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
        webSocket.close(NORMAL_CLOSURE, null)
        frames.trySend(Frame.Ended(if (code == TOO_BIG_CLOSURE) FRAME_TOO_BIG else CONNECTION_CLOSED))
    }

    override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
        frames.trySend(Frame.Ended(CONNECTION_CLOSED))
    }

    override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
        frames.trySend(Frame.Ended(if (response?.code == UNAUTHORIZED) SOCKET_REFUSED else CONNECTION_CLOSED))
    }
}

private class Connection(val socket: WebSocket, val frames: Channel<Frame>) {
    val peer = RpcPeer { socket.send(it) }
    val answered = mutableSetOf<RpcId>()
    val received = mutableSetOf<String>()
    val forms = mutableMapOf<QuestionAsk, SideForm>()
    val childAsks = mutableMapOf<Ask, ChildRef>()
    var hostFeatures = emptyList<String>()
    var childSessions = false
    var queueFeatures = emptyList<String>()
    var activePrompt: String? = null
    var admission: Admission? = null
    var rewriting = false
    var outdated = false
    var retrying = false
}

private class Admission(val prompt: String, val message: String, val clearDraft: () -> Unit)

internal class ChatController(
    private val link: ChatLink,
    opening: Opening?,
    private val outbox: Outbox,
    dispatcher: CoroutineDispatcher = Dispatchers.Main.immediate,
    private var target: String? = null,
    private val recent: Session? = null,
    initialFresh: Fresh? = null,
    private val handoff: Launch? = null,
    private val worker: CoroutineDispatcher = Dispatchers.Default,
    val side: SideConversation = SideConversation(),
    private val choices: StartChoices = StartChoices({ null }, { _, _ -> }),
    private val chats: RecentChats? = null,
    private val newId: () -> String = { UUID.randomUUID().toString() },
) {
    private val scope = CoroutineScope(SupervisorJob() + dispatcher)
    private val transcript = Transcript()
    val children = ChildWork(scope) { transcript.notice("guidance:${it.id}:${it.ref.run}", "${it.label} ended before reading the guidance.", NoticeTone.Warning) }
    private var node = opening?.node?.takeIf { it.isNotBlank() } ?: SELF_NODE
    private val host = opening?.host?.takeIf { node == SELF_NODE }
    private var sessionId = opening?.id
    private var cwd: String? = null
    private var renamed: String? = null
    private var current: Connection? = null
    private var connecting: Job? = null
    private var retryable = true
    private var changing = false
    private var managing = false
    var models: ModelCatalog? = null
        private set
    private var complete = true
    private val mutableState = MutableStateFlow(ChatState(sessionId = sessionId, title = opening?.title?.takeIf { it.isNotBlank() } ?: NEW_TITLE,
        entries = row()?.let { chats?.get(it) }.orEmpty(),
        fresh = initialFresh.takeIf { handoff == null || handoff.destination == handoff.shown.item.place.key },
        source = handoff?.shown.takeIf { opening == null }, changedSource = handoff?.changed))

    init {
        if (handoff != null) target = handoff.destination
    }

    val state: StateFlow<ChatState> = mutableState.asStateFlow()

    fun start() {
        if (connecting?.isActive == true || current != null) return
        reconnect()
        row()?.takeIf { state.value.entries.isEmpty() }?.let { row -> scope.launch {
            val entries = chats?.find(row) ?: return@launch
            mutableState.update { if (it.entries.isEmpty() && it.phase != Phase.Ready) it.copy(entries = entries) else it }
        } }
    }

    fun resume() {
        if (retryable && state.value.phase is Phase.Offline && connecting?.isActive != true) reconnect()
    }

    fun pause() {
        connecting?.cancel()
        if (state.value.phase !is Phase.Offline) lost(current, CONNECTION_CLOSED)
    }

    fun reconnect() {
        retryable = true
        connecting?.cancel()
        connecting = scope.launch { connect() }
    }

    fun close() {
        drop()
        side.hide()
        scope.cancel()
    }

    fun choose(place: Place) {
        if (sessionId != null || state.value.sending || place !in state.value.places || state.value.phase == Phase.Connecting) return
        if (state.value.source != null) return
        target = place.key
        mutableState.update { it.copy(place = place, fresh = null, notice = null) }
        if (current == null || node != place.node || state.value.phase != Phase.Ready) {
            mutableState.update { it.copy(phase = Phase.Connecting) }
            reconnect()
        }
    }

    fun worktree(choice: Fresh?) {
        val source = state.value.source?.item
        if (source != null && (!source.card || source.place.key != state.value.place?.key)) return
        if (sessionId == null && state.value.place?.tree != null && state.value.canSend) mutableState.update { it.copy(fresh = choice) }
    }

    suspend fun bases(source: Place): List<String> {
        val path = "${nodePrefix(source.node)}/worktrees/${pathSegment(requireNotNull(source.tree))}/git/refs"
        val result = JSONObject(link.request(GET, path))
        return result.objects("branches").map { "refs/heads/${it.getString("name")}" } +
            result.objects("remotes").map { "refs/remotes/${it.getString("name")}" }
    }

    fun configure(configId: String, value: String) {
        val connection = current ?: return
        val state = state.value
        if (!state.canConfigure(configId)) return
        val id = sessionId
        if (id == null) {
            state.start?.option(configId)?.choice(value) ?: return
            choices.choose(node, models, configId, value)
            mutableState.update { it.copy(start = choices.controls(node, models)) }
            return
        }
        val params = state.controls?.params(id, configId, value) ?: return
        mutableState.update { it.copy(configuring = true, notice = null) }
        scope.launch {
            try {
                val response = withTimeoutOrNull(CONFIG_TIMEOUT_MS) { connection.peer.request(SET_CONFIG_OPTION, params) }
                if (response == null) {
                    lost(connection, CONFIG_TIMEOUT)
                    return@launch
                }
                if (connection === current) mutableState.update {
                    it.copy(controls = it.controls?.updated(response) ?: ChatControls(emptyList(), null, null))
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                if (connection === current) mutableState.update { it.copy(notice = reason(failure)) }
            } finally {
                if (connection === current) {
                    mutableState.update { it.copy(configuring = false) }
                    drain()
                }
            }
        }
    }

    /** Sends the request of [taskId], or of the chat itself, once more, or ends the wait before its next try. */
    fun sendAgain(taskId: String?) = steer(RETRY_NOW, JSONObject(), taskId)

    /** Moves the running work of [taskId], or of the chat itself, to [model]. */
    fun switchModel(model: String, taskId: String?) = steer(LIVE_SWITCH, JSONObject().put("model", model), taskId)

    private fun steer(method: String, params: JSONObject, taskId: String?) {
        val connection = current ?: return
        params.put("sessionId", sessionId ?: return).putOpt("taskId", taskId)
        scope.launch {
            val problem = try {
                if (withTimeoutOrNull(CONFIG_TIMEOUT_MS) { connection.peer.request(method, params) } == null) STEER_TIMEOUT else null
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                reason(failure)
            }
            if (connection === current && problem != null) mutableState.update { it.copy(notice = problem) }
        }
    }

    /** Takes the prompt [entry] and everything after it out of the conversation, and hands it back to edit in place of
     * [draft]. Its text is handed back at once, as the answer that carries all of it can get lost. */
    fun editPrompt(entry: Entry, draft: Draft, returned: (Draft) -> Unit) {
        val at = offered(entry, RowChange.Edit) ?: return
        if (entry is Message) returned(Draft(entry.sent?.text ?: entry.text))
        rewrite(SESSION_REWIND, JSONObject().put("messageId", at.getString("messageId")), { returned(draft) }) { answer ->
            returned(restoredDraft(answer.optJSONArray("prompt")))
        }
    }

    fun retryPrompt(entry: Entry) {
        val connection = current ?: return
        offered(entry, RowChange.Retry) ?: return
        connection.retrying = true
        mutableState.update { it.copy(sending = true, notice = null) }
        scope.launch {
            try {
                connection.peer.request(SESSION_RETRY, JSONObject().put("sessionId", sessionId))
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                if (connection === current && connection.retrying) mutableState.update { it.copy(notice = reason(failure)) }
            } finally {
                retried(connection)
                drain()
            }
        }
    }

    /** The request of a retry is answered only when its turn ends, so the turn's start says it was taken. */
    private fun retried(connection: Connection) {
        if (!connection.retrying) return
        connection.retrying = false
        mutableState.update { it.copy(sending = false) }
    }

    fun fork(entry: Entry, opened: (Fork) -> Unit) {
        val at = offered(entry, RowChange.ForkBefore) ?: offered(entry, RowChange.Fork) ?: return
        val params = JSONObject().put("cwd", cwd ?: return).put("mcpServers", JSONArray())
        if (REVERT_AT_FEATURE in state.value.features) params.put("at", at) else params.put("messageId", at.getString("messageId"))
        rewrite(SESSION_FORK, params) { answer ->
            val offer = answer.optJSONObject("_meta")?.optJSONObject("caudra")?.optJSONObject("fork")
            val draft = offer?.optJSONArray("draft")?.let { restoredDraft(it) }
            val sent = (entry as? Message)?.sent?.files.orEmpty().count { it.kind == FileKind.Pdf }
            if (draft != null && draft.files.count { it.mime == PDF_TYPE } < sent) warn(ATTACHMENTS_LOST)
            opened(Fork(answer.getString("sessionId"), state.value.title, draft, listOfNotNull(offer?.text("warning"), state.value.notice).joinToString("\n").ifEmpty { null }))
        }
    }

    fun revert(entry: Entry, mode: RestoreMode, said: (String) -> Unit) {
        val at = offered(entry, RowChange.Revert) ?: return
        rewrite(SESSION_REVERT, JSONObject().put("at", at).put("mode", mode.wire)) { say(it, said) }
    }

    fun undoRevert(said: (String) -> Unit) {
        if (state.value.canUndoRevert) rewrite(SESSION_UNREVERT, JSONObject()) { answer ->
            say(answer) { said(UNDONE) }
        }
    }

    /** Implements the finished plan here, or in a fresh session that [done] gets. */
    fun implementPlan(clearContext: Boolean, done: (Fork?) -> Unit) {
        if (!state.value.canImplementPlan) return
        val id = sessionId ?: return
        rewrite(IMPLEMENT_PLAN, JSONObject().put("clearContext", clearContext), before = { if (!clearContext) follow(node, id) }) { answer ->
            val warning = answer.text("warning")
            val fresh = answer.text("sessionId")?.let { Fork(it, NEW_TITLE, null, warning) }
            if (fresh != null) follow(node, fresh.id) else if (warning != null) warn(warning)
            done(fresh)
        }
    }

    /** Readies live progress for a turn that starts in [session]. */
    private suspend fun follow(node: String, session: String) = withTimeoutOrNull(FOLLOW_TIMEOUT_MS) { link.beforePrompt(host ?: node, session) }

    fun warn(text: String) = mutableState.update { it.copy(notice = text) }

    private fun say(answer: JSONObject, said: (String) -> Unit) {
        val (text, changed) = restored(answer.text("status"))
        if (changed) said(text) else warn(text)
    }

    private fun offered(entry: Entry, change: RowChange): JSONObject? = entry.anchor().takeIf { change in state.value.rowChanges(entry) }

    private suspend fun restoredDraft(blocks: JSONArray?): Draft {
        val (draft, complete) = withContext(worker) { promptDraft(blocks ?: JSONArray()) }
        if (!complete) warn(ATTACHMENTS_LOST)
        return draft
    }

    /** Asks for one change of the saved conversation. A reload it calls for waits for its answer, which the old connection carries. */
    private fun rewrite(
        method: String, params: JSONObject, refused: () -> Unit = {}, before: suspend () -> Unit = {}, done: suspend (JSONObject) -> Unit,
    ) {
        val connection = current ?: return
        connection.rewriting = true
        mutableState.update { it.copy(sending = true, notice = null) }
        scope.launch {
            try {
                before()
                val answer = withTimeoutOrNull(REWRITE_TIMEOUT_MS) { connection.peer.request(method, params.put("sessionId", sessionId)) }
                if (answer == null) lost(connection, REWRITE_UNKNOWN) else done(answer)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                if (failure is RpcError) refused()
                if (connection === current) warn(reason(failure)) else if (failure is ConnectionLost) warn(REWRITE_UNKNOWN)
            } finally {
                connection.rewriting = false
                mutableState.update { it.copy(sending = false) }
                if (connection === current && connection.outdated) reconnect() else drain()
            }
        }
    }

    private fun controls(result: JSONObject) = ChatControls.parse(result) ?: ChatControls(emptyList(), null, null)

    fun create() {
        val connection = current ?: return
        if (sessionId != null || !state.value.canSend || state.value.source != null) return
        mutableState.update { it.copy(sending = true, notice = null) }
        scope.launch {
            try {
                startSession(connection)
                val problem = settle(connection)
                if (problem != CHECK_PERMISSIONS) mutableState.update { it.copy(notice = problem) }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                mutableState.update { it.copy(notice = reason(failure)) }
            } finally {
                mutableState.update { it.copy(sending = false) }
            }
        }
    }

    fun dismissNotice() {
        mutableState.update { it.copy(notice = null) }
    }

    private fun sessionFeatures(connection: Connection, result: JSONObject) {
        val id = sessionId ?: return
        val meta = result.optJSONObject("_meta")?.optJSONObject("caudra")
        val features = meta?.strings("features").orEmpty()
        side.features = if (meta?.has("features") == true) features else connection.hostFeatures
        mutableState.update { it.copy(features = features, pendingRevert = meta?.optBoolean("pendingRevert") == true) }
        if (connection.childSessions) children.ready(side.features)
        if ("queue/lanes" !in features) return
        connection.queueFeatures = features
        scope.launch {
            try {
                val value = withTimeoutOrNull(QUEUE_TIMEOUT) {
                    connection.peer.request("${QUEUE_PREFIX}list", JSONObject().put("sessionId", id))
                }
                if (value != null) queueChanged(connection, value)
                else if (current === connection && state.value.owner == null) mutableState.update { it.copy(notice = "Couldn’t load the prompt queue.") }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                if (current === connection) mutableState.update { it.copy(notice = "Couldn’t load the prompt queue.") }
            }
        }
    }

    private fun queueChanged(connection: Connection, value: JSONObject) {
        if (connection !== current || connection.queueFeatures.isEmpty()) return
        val queue = OwnerQueue.parse(value, connection.queueFeatures) ?: return
        if (queue.revision <= (state.value.owner?.revision ?: -1L)) return
        mutableState.update { it.copy(owner = queue) }
        val pending = connection.admission ?: return
        if (queue.items.any { it.messageId == pending.message }) accepted(connection, pending)
    }

    private fun accepted(connection: Connection, pending: Admission) {
        if (current !== connection || connection.admission !== pending) return
        connection.admission = null
        pending.clearDraft()
        mutableState.update { it.copy(sending = false) }
    }

    fun enqueue(text: String, clearDraft: () -> Unit) {
        sideCommand(text)?.let { sendSideCommand(it, emptyList(), clearDraft); return }
        val connection = current ?: return
        val id = sessionId ?: return
        if (!state.value.canQueue || text.isBlank()) return
        val problem = attachmentError(text, emptyList())
        if (problem != null) {
            mutableState.update { it.copy(notice = problem) }
            return
        }
        val pending = Admission(newId(), MessageIds.next(), clearDraft)
        connection.admission = pending
        mutableState.update { it.copy(sending = true, notice = null) }
        scope.launch {
            delay(QUEUE_TIMEOUT)
            if (current === connection && connection.admission === pending) {
                connection.admission = null
                mutableState.update { it.copy(sending = false, notice = QUEUE_UNKNOWN) }
            }
        }
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            val params = promptParams(id, pending.prompt, pending.message, text.trim())
            params.getJSONObject("_meta").getJSONObject("caudra").put("delivery", Lane.Next.wire)
            try {
                val answer = connection.peer.request(SESSION_PROMPT, params)
                accepted(connection, pending)
                finishPrompt(connection, pending.prompt, answer.text("stopReason"))
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                if (current === connection) {
                    if (connection.admission === pending) {
                        connection.admission = null
                        mutableState.update { it.copy(sending = false) }
                    }
                    if (!finishPrompt(connection, pending.prompt, failure = failure)) mutableState.update { it.copy(notice = reason(failure)) }
                }
            }
        }
    }

    private fun finishPrompt(connection: Connection, id: String, stopReason: String? = null, failure: Exception? = null): Boolean {
        if (current !== connection || connection.activePrompt != id) return false
        connection.activePrompt = null
        transcript.turnEnded(id, stopReason, failure?.let(::reason), (failure as? RpcError)?.refusal)
        mutableState.update { it.copy(running = false, stopping = false) }
        flush()
        return true
    }

    private fun queueConnection(queue: OwnerQueue, item: WaitingPrompt, action: QueueAction): Connection? {
        val state = state.value
        if (state.owner !== queue || state.phase != Phase.Ready || state.asks.isNotEmpty() || state.sending) return null
        val mode = state.controls?.option(MODE_OPTION)?.current
        return current?.takeIf { action in queue.actions(item, mode) }
    }

    suspend fun queuedText(queue: OwnerQueue, item: WaitingPrompt): String? {
        val connection = queueConnection(queue, item, QueueAction.Edit) ?: return null
        return try {
            val params = JSONObject().put("sessionId", sessionId).put("id", item.id)
            val result = withTimeoutOrNull(QUEUE_TIMEOUT) { connection.peer.request("${QUEUE_PREFIX}get", params) }
            val prompt = result?.optJSONArray("prompt") ?: return null
            if (state.value.owner !== queue || prompt.length() != 1) return null
            prompt.optJSONObject(0)?.takeIf { it.text("type") == "text" }?.text("text")
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            null
        }
    }

    suspend fun changeQueue(queue: OwnerQueue, item: WaitingPrompt, action: QueueAction, text: String = ""): String? {
        val id = sessionId ?: return QUEUE_STALE
        val connection = queueConnection(queue, item, action) ?: return QUEUE_STALE
        if (action == QueueAction.Edit) {
            if (text.isBlank()) return "Enter a prompt."
            attachmentError(text, emptyList())?.let { return it }
        }
        return try {
            val params = action.params(id, queue.revision, item, text)
            val result = withTimeoutOrNull(QUEUE_TIMEOUT) { connection.peer.request(QUEUE_PREFIX + action.method, params) }
            if (connection !== current) return QUEUE_UNKNOWN
            val listing = result?.optJSONObject("queue") ?: return QUEUE_UNKNOWN
            queueChanged(connection, listing)
            if (state.value.owner === queue && result.optJSONObject("outcome")?.text("status") == "applied") return QUEUE_UNKNOWN
            when (result.optJSONObject("outcome")?.text("status")) {
                "applied" -> null
                "stale" -> QUEUE_STALE
                "notApplied" -> "The queue didn’t change. Check the latest prompts."
                else -> QUEUE_UNKNOWN
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            QUEUE_UNKNOWN
        }
    }

    suspend fun output(ref: OutputRef): List<OutputSection> = output(ref, null)

    suspend fun output(ref: OutputRef, child: Child?): List<OutputSection> {
        val connection = checkNotNull(current)
        val id = checkNotNull(sessionId)
        fun verify() {
            check(current === connection && id == sessionId && state.value.phase == Phase.Ready)
            fun contains(entries: List<Entry>) = entries.any { it is ToolCall && it.deferred == ref }
            if (child == null) check(contains(state.value.entries) || side.exchanges.any { contains(it.entries) })
            else check(children.state.value.any { it.ref == child.ref && contains(it.entries) })
        }
        val buffer = ref.fetch(child?.sessionId ?: id) { params ->
            verify()
            connection.peer.request(OUTPUT_METHOD, params)
        }
        val sections = withContext(worker) { outputSections(buffer) }
        verify()
        return sections
    }

    fun takeReturned() {
        mutableState.update { it.copy(returned = null) }
    }

    fun acceptChange(updated: Handoff) {
        if (state.value.changedSource === updated && !state.value.sending) {
            handoff?.shown = updated
            handoff?.changed = null
            mutableState.update { it.copy(source = updated, changedSource = null, notice = null) }
        }
    }

    fun startFromQueue(text: String) {
        val shown = state.value.source ?: return
        val launch = handoff ?: return
        val connection = current ?: return
        if (sessionId != null || launch.session != null || !state.value.canSend || state.value.changedSource != null || text.isBlank()) return
        val card = shown.item.card
        val message = if (card) text else shown.text
        mutableState.update { it.copy(sending = true, notice = null) }
        scope.launch {
            try {
                val id = startSession(connection) {
                    val latest = launch.read(shown.item)
                    if (connection !== current) throw ConnectionLost(CONNECTION_CLOSED)
                    if (!shown.unchanged(latest)) {
                        launch.changed = latest
                        mutableState.update { it.copy(changedSource = latest) }
                        throw IllegalStateException("This changed. Review the update before starting.")
                    }
                }
                launch.session = id
                launch.started(id)
                val problem = settle(connection)
                mutableState.update { it.copy(sending = false, source = null) }
                if (!card || problem != null || !send(message)) {
                    val notice = problem ?: CHECK_PERMISSIONS
                    mutableState.update { it.copy(returned = Draft(message), notice = notice.takeIf { card || it != CHECK_PERMISSIONS }) }
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                mutableState.update { it.copy(sending = false, notice = reason(failure)) }
            }
        }
    }

    fun send(text: String, files: List<Attachment> = emptyList(), onQueued: (() -> Unit)? = null): Boolean {
        sideCommand(text)?.let { return sendSideCommand(it, files, onQueued) }
        val prompt = text.trim()
        val draft = Draft(prompt, files)
        val connection = current
        if (!draft.sendable || changing || !state.value.canCompose || state.value.source != null) return false
        if (state.value.phase == Phase.Ready && !state.value.attachments.accepts(files)) {
            mutableState.update { it.copy(notice = UNSUPPORTED_ATTACHMENT) }
            return false
        }
        val direct = state.value.pending.isEmpty() && connection != null
        val controls = state.value.controls
        val restore = draft.takeIf { onQueued == null }
        mutableState.update { it.copy(sending = true, notice = null) }
        scope.launch {
            try {
                val problem = withContext(worker) { attachmentError(prompt, files) }
                if (problem != null) {
                    mutableState.update { it.copy(returned = restore, notice = problem) }
                    return@launch
                }
                val creating = sessionId == null
                val id = sessionId ?: startSession(requireNotNull(connection))
                val unsettled = if (creating) settle(requireNotNull(connection)) else null
                if (unsettled != null) {
                    mutableState.update { it.copy(returned = restore, notice = unsettled) }
                    return@launch
                }
                val entry = PendingPrompt(node, id, state.value.title, MessageIds.next(), newId(), prompt, files = files)
                val expected = if (creating) state.value.controls else controls
                if (!change { outbox.add(entry) }) {
                    mutableState.update { it.copy(returned = restore) }
                    return@launch
                }
                onQueued?.invoke()
                if (direct && current === connection && state.value.controls == expected) {
                    mutableState.update { it.copy(sending = false) }
                    drain(entry)
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                mutableState.update { it.copy(returned = restore, notice = reason(failure)) }
            } finally {
                mutableState.update { it.copy(sending = false) }
                drain()
            }
        }
        return true
    }

    private fun sendSideCommand(request: SideQuestion, files: List<Attachment>, clearDraft: (() -> Unit)?): Boolean {
        val problem = when {
            files.isNotEmpty() -> "Remove attachments before asking a side question."
            sessionId == null -> "Open a session before asking a side question."
            state.value.phase != Phase.Ready -> "Reconnect to ask a side question."
            !side.supported -> SIDE_UNSUPPORTED
            else -> null
        }
        if (problem != null) {
            mutableState.update { it.copy(notice = problem) }
            return false
        }
        side.show()
        if (request.label.isNotBlank() && !askSide(request)) return false
        clearDraft?.invoke()
        return true
    }

    fun formFor(ask: QuestionAsk): SideForm? {
        if (state.value.asks.firstOrNull() !== ask || !side.supported || "btw/clarify" !in side.features) return null
        return current?.forms?.get(ask)
    }

    fun applySuggestion(ask: QuestionAsk, drafts: List<QuestionDraft>, note: String = ""): SideForm.Applied? {
        val form = formFor(ask) ?: return null
        val last = side.exchanges.lastOrNull() ?: return null
        if (form !== side.about || last.formKey !== form.key || !side.canSuggest || side.busy) return null
        val next = form.apply(drafts, note, last.suggestion ?: return null)
        if (next == null) {
            side.error = "The suggestion didn’t change any answers."
            return null
        }
        last.used()
        side.hide()
        return next
    }

    fun askSide(request: SideQuestion): Boolean {
        val connection = current ?: return false
        val id = sessionId ?: return false
        val form = request.form
        if (form !== side.about || form != null && formFor(form.ask) !== form) return false
        if (state.value.phase != Phase.Ready || !side.begin(request)) return false
        val params = request.params(id, side.fresh, "btw/tasks" in side.features)
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                val reply = withTimeoutOrNull(PAGE_TIMEOUT_MS) { connection.peer.request(BTW_ASK, params) }
                if (current !== connection) return@launch
                if (reply == null || reply.text("asideId").isNullOrBlank()) {
                    side.refused("The server didn’t confirm the side question.")
                } else side.accepted(request, reply)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                if (current === connection) side.refused(reason(failure))
            }
        }
        return true
    }

    fun stopSide() {
        val connection = current ?: return
        val id = sessionId ?: return
        val active = side.active ?: return
        if (side.stopping != null || side.sending || active.runId == null && active.from != null) return
        side.stopping = active
        val params = JSONObject().put("sessionId", id).put("runId", active.runId)
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                val reply = withTimeoutOrNull(PAGE_TIMEOUT_MS) { connection.peer.request(BTW_CANCEL, params) }
                if (current === connection && side.stopping === active && reply?.optBoolean("cancelled") != true) {
                    side.stopping = null
                    side.error = "Couldn’t stop the side question."
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                if (current === connection && side.stopping === active) {
                    side.stopping = null
                    side.error = reason(failure)
                }
            }
        }
    }

    fun manage(open: Boolean) {
        managing = open
        if (!open) drain()
    }

    fun takeBack(entry: PendingPrompt, edit: Boolean) {
        if (changing || state.value.sending || entry !in state.value.held) return
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            if (change { outbox.replace(entry, null) } && edit) mutableState.update { it.copy(returned = Draft(entry.text, entry.files)) }
            drain()
        }
    }

    fun resend(entry: PendingPrompt, reviewed: ChatControls) {
        if (reviewed == state.value.controls && state.value.pending.firstOrNull() == entry) drain(entry)
    }

    fun stop() {
        val id = sessionId ?: return
        val connection = current ?: return
        if (!state.value.running) return
        if (connection.peer.notify(SESSION_CANCEL, JSONObject().put("sessionId", id))) {
            mutableState.update { it.copy(stopping = true) }
        } else {
            mutableState.update { it.copy(notice = NOT_SENT) }
        }
    }

    fun select(ask: PermissionAsk, option: PermissionOption, reviewed: Boolean, confirmed: Boolean = false): Boolean {
        if (option in ask.lasting && !confirmed) return false
        if (option !in ask.options || (option.allows && !(ask.review.faithful && reviewed))) return false
        return answer(ask, ask.selected(option))
    }

    fun submit(ask: QuestionAsk, drafts: List<QuestionDraft>, reviewed: Boolean, note: String = ""): Boolean {
        if (!reviewed) return false
        return answer(ask, ask.reply(drafts, note) ?: return false)
    }

    fun submitSecret(ask: QuestionAsk, value: String, reviewed: Boolean): Boolean {
        if (!reviewed || ask !in state.value.asks) return false
        return answer(ask, ask.secretReply(value) ?: return false)
    }

    fun dismiss(ask: Ask): Boolean {
        if (ask is QuestionAsk && ask.deferred) {
            if (ask !in state.value.asks) return false
            withoutAsk(ask.id)
            return true
        }
        return answer(ask, ask.dismissal)
    }

    private fun answer(ask: Ask, result: JSONObject): Boolean {
        val connection = current ?: return false
        if (state.value.phase != Phase.Ready || ask !in state.value.asks) return false
        if (ask.sessionId != sessionId && children.owner(ask.sessionId) != (connection.childAsks[ask] ?: return false)) return false
        withoutAsk(ask.id)
        if (!connection.peer.respond(ask.id, result)) {
            mutableState.update { it.copy(notice = ANSWER_NOT_SENT) }
            return false
        }
        connection.answered.add(ask.id)
        return true
    }

    private suspend fun connect() {
        drop()
        models = null
        mutableState.update { it.copy(phase = Phase.Connecting, asks = emptyList(), running = false, stopping = false, inFlight = null, retrySafe = false, owner = null, start = null) }
        val frames = Channel<Frame>(Channel.UNLIMITED)
        var connection: Connection? = null
        try {
            if (!state.value.queueReady) refreshQueue(outbox.load())
            if (sessionId == null) {
                places()
                val destination = state.value.place
                if (destination == null) {
                    mutableState.update { it.copy(phase = Phase.Ready) }
                    return
                }
                node = destination.node
            }
            val ticket = JSONObject(link.request(POST, TICKET_PATH)).getString(TICKET_FIELD)
            val socket = link.socket(socketPath(host ?: node, sessionId), listOf(ACP_PROTOCOL, TICKET_PROTOCOL_PREFIX + ticket), FrameListener(frames))
            val opened = Connection(socket, frames)
            connection = opened
            current = opened
            scope.launch { pump(opened) }
            val id = sessionId
            val (init, cwd) = coroutineScope {
                val directory = id?.let { async {
                    JSONObject(link.request(GET, "${nodePrefix(host ?: node)}/sessions/${pathSegment(it)}")).getString("cwd")
                } }
                opened.peer.request(INITIALIZE, initializeParams()) to directory?.await()
            }
            if (current !== opened) return
            this.cwd = cwd
            val capabilities = init.optJSONObject("agentCapabilities")
            val extensions = capabilities?.optJSONObject("_meta")?.optJSONObject("caudra")
            val features = extensions?.strings("features").orEmpty()
            opened.childSessions = extensions?.opt("childSessions") == true && extensions.opt("childWork") == true
            opened.hostFeatures = features
            if (id == null && START_MODEL_FEATURE in features) models = ModelCatalog.parse(init.optJSONObject("_meta")?.optJSONObject("caudra"))
            val attachments = AttachmentSupport.parse(capabilities?.optJSONObject("promptCapabilities"), "prompt/pdf" in features)
            val loaded = if (id != null && cwd != null) {
                transcript.reload()
                if (opened.childSessions) children.attach(ChildRpc(opened.peer::request), id)
                opened.peer.request(SESSION_LOAD, loadParams(id, cwd))
            } else null
            if (current === opened) {
                if (loaded != null) transcript.reloaded()
                val entries = transcript.snapshot()
                complete = loaded == null || !History.partial(loaded)
                val progress = transcript.progress(complete)
                mutableState.update { it.copy(phase = Phase.Ready, retrySafe = PROMPT_RETRY in features, attachments = attachments,
                    entries = entries, title = renamed ?: transcript.title ?: it.title, progress = progress, prefill = transcript.prefill, wait = transcript.wait,
                    controls = loaded?.let(::controls), history = loaded?.let(History::fromLoad),
                    start = if (id == null) choices.controls(node, models) else null) }
                if (loaded != null) sessionFeatures(opened, loaded)
                drain()
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            if (connection == null || current === connection) {
                frames.close()
                if (failure is RpcError && failure.code == SESSION_IN_USE) {
                    lost(connection, HELD, held = true)
                    val blocked = state.value.phase
                    if (canTransfer()) mutableState.update {
                        if (it.phase === blocked) it.copy(phase = Phase.Offline(TRANSFERABLE, held = true)) else it
                    }
                } else lost(connection, if (state.value.queueReady) reason(failure) else OUTBOX_ERROR)
            }
        }
    }

    fun earlier() {
        val connection = current ?: return
        val id = sessionId ?: return
        val history = state.value.history ?: return
        if (state.value.phase != Phase.Ready || history.loading) return
        mutableState.update { it.copy(history = history.copy(loading = true, failed = false)) }
        scope.launch {
            try {
                val result = checkNotNull(withTimeoutOrNull(PAGE_TIMEOUT_MS) {
                    connection.peer.request(SESSION_TRANSCRIPT, history.params(id))
                })
                if (connection !== current) return@launch
                if (result.opt("snapshotChanged") == true) {
                    reconnect()
                    return@launch
                }
                val (page, previous) = withContext(worker) { history.page(result) }
                if (connection !== current) return@launch
                transcript.prepend(page)
                if (previous == null) complete = true
                val entries = transcript.snapshot()
                val progress = transcript.progress(complete)
                mutableState.update { it.copy(entries = entries, history = previous, progress = progress) }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                if (connection === current) mutableState.update { it.copy(history = history.copy(failed = true)) }
            }
        }
    }

    private suspend fun places(requireChoice: Boolean = false) {
        val catalog = catalog(link.machine) { link.request(GET, it) }
        val found = if (catalog.places.any { it.node == SELF_NODE }) catalog.places else home() + catalog.places
        val last = recent?.let(catalog::forSession)
        if (target == null && last == null) choices.forgetLast()
        val selected = when {
            requireChoice -> null
            target != null -> found.find { it.key == target }
            else -> last ?: found.firstOrNull { it.node == SELF_NODE }
        }
        if (selected != null) target = selected.key
        val notice = when {
            target == "" -> UNCERTAIN
            found.isEmpty() -> NO_PROJECTS
            selected == null && target != null -> MOVED
            catalog.incomplete -> "Some linked nodes didn’t respond."
            else -> null
        }
        mutableState.update { it.copy(places = found, place = selected, fresh = it.fresh.takeIf { selected != null }, notice = notice) }
    }

    private suspend fun home(): List<Place> {
        val folders = JSONObject(link.request(GET, "${nodePrefix(SELF_NODE)}/folders"))
        val root = folders.text("home") ?: folders.text("path") ?: return emptyList()
        return listOf(Place(baseName(root), root, "", machine = link.machine))
    }

    private fun refreshQueue(rows: List<PendingPrompt>) {
        val pending = rows.filter { it.node == node && it.session == sessionId }
        mutableState.update { it.copy(queueReady = true, pending = pending) }
    }

    private suspend fun change(write: suspend () -> List<PendingPrompt>): Boolean {
        changing = true
        try {
            refreshQueue(write())
            return true
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            mutableState.update { it.copy(queueReady = false, notice = OUTBOX_ERROR) }
            return false
        } finally {
            changing = false
        }
    }

    private fun drain(confirmed: PendingPrompt? = null) {
        val connection = current ?: return
        val state = state.value
        if (changing || !state.queueReady || state.sending || state.phase != Phase.Ready) return
        val entry = state.pending.firstOrNull() ?: return
        if (entry.messageId in connection.received) {
            scope.launch(start = CoroutineStart.UNDISPATCHED) {
                if (change { outbox.replace(entry, null) }) drain()
            }
            return
        }
        if (!state.canSend || state.inFlight != null || !state.attachments.accepts(entry.files)) return
        if (entry != confirmed && (managing || state.controls?.elevated != false || entry.delivery == Delivery.Rejected ||
                entry.delivery == Delivery.Uncertain && !state.retrySafe)) return
        mutableState.update { it.copy(inFlight = entry.messageId) }
        scope.launch { prompt(connection, entry, state.controls) }
    }

    private suspend fun prompt(connection: Connection, entry: PendingPrompt, controls: ChatControls?) {
        val attempt = entry.copy(delivery = Delivery.Uncertain)
        try {
            val submit = connection.peer.preparePrompt(entry, worker)
            if (current !== connection || entry.messageId in connection.received) return
            follow(entry.node, entry.session)
            if (current !== connection || entry.messageId in connection.received) return
            if (!change { outbox.replace(entry, attempt) }) return
            if (current !== connection || !state.value.canSend || controls != state.value.controls || entry.messageId in connection.received) {
                change { outbox.replace(attempt, entry) }
                return
            }
            transcript.sent(entry.messageId, entry.text, entry.files.map { it.sentFile() })
            flush()
            connection.activePrompt = entry.promptId
            mutableState.update { it.copy(running = true) }
            val answer = submit()
            connection.received.add(entry.messageId)
            finishPrompt(connection, entry.promptId, answer.text("stopReason"))
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: RpcError) {
            if (current === connection) {
                if (failure.limited) connection.received.add(attempt.messageId)
                val refused = attempt in state.value.pending && attempt.messageId !in connection.received
                val told = finishPrompt(connection, entry.promptId, failure = failure.takeUnless { refused })
                if (refused || !told) mutableState.update { it.copy(notice = reason(failure)) }
                if (refused) {
                    transcript.withdraw(attempt.messageId)
                    flush()
                    change { outbox.replace(attempt, attempt.copy(delivery = Delivery.Rejected)) }
                }
            }
        } catch (failure: ConnectionLost) {
            lost(connection, reason(failure))
        } finally {
            if (current === connection) mutableState.update { it.copy(inFlight = null) }
            drain()
        }
    }

    private suspend fun startSession(connection: Connection, verify: (suspend () -> Unit)? = null): String {
        val source = state.value.place ?: throw IllegalStateException(NO_PLACE)
        val fresh = state.value.fresh
        if (connection !== current) throw ConnectionLost(CONNECTION_CLOSED)
        if (source.node != node || !source.available { link.request(GET, it) }) {
            if (current === connection) {
                mutableState.update { it.copy(place = null, fresh = null) }
                places(requireChoice = true)
            }
            throw IllegalStateException(MOVED)
        }
        if (connection !== current) throw ConnectionLost(CONNECTION_CLOSED)
        if (verify != null) {
            val origin = requireNotNull(state.value.source).item.place
            check(handoff?.destination == source.key && origin.node == node && origin.project == source.project) { MOVED }
            if (source.key != origin.key && !origin.available { link.request(GET, it) }) throw IllegalStateException(MOVED)
            verify()
        }
        val place = if (fresh == null) source else createTree(source, fresh)
        if (fresh != null && verify != null) {
            check(place.available { link.request(GET, it) } && source.available { link.request(GET, it) }) { MOVED }
            verify()
        }
        if (connection !== current) throw ConnectionLost(CONNECTION_CLOSED)
        val model = state.value.start?.option(MODEL_OPTION)?.current?.takeIf { it != NODE_DEFAULT }
        val result = connection.peer.request(SESSION_NEW, newSessionParams(place.root, model))
        if (connection !== current) throw ConnectionLost(CONNECTION_CLOSED)
        val id = result.getString("sessionId")
        sessionId = id
        cwd = place.root
        if (connection.childSessions) children.attach(ChildRpc(connection.peer::request), id)
        mutableState.update { it.copy(sessionId = id, controls = controls(result)) }
        sessionFeatures(connection, result)
        return id
    }

    private suspend fun settle(connection: Connection): String? {
        val start = state.value.start
        for (id in listOf(MODEL_OPTION, EFFORT_OPTION, PERMISSIONS_OPTION)) {
            val option = start?.option(id) ?: continue
            if (option.current != NODE_DEFAULT && !settle(connection, start, option)) {
                return "Couldn’t set ${option.name} to ${option.currentName}. Check Controls before sending."
            }
        }
        val chosen = start?.option(PERMISSIONS_OPTION)?.current ?: NODE_DEFAULT
        return CHECK_PERMISSIONS.takeIf { chosen == NODE_DEFAULT && state.value.controls?.elevated != false }
    }

    private suspend fun settle(connection: Connection, start: ChatControls, option: ControlOption): Boolean {
        val controls = state.value.controls ?: return false
        if (option.id == EFFORT_OPTION) {
            val model = start.option(MODEL_OPTION)?.current?.ifEmpty { models?.default?.id }
            if (controls.option(MODEL_OPTION)?.current != model) return false
        }
        if (controls.option(option.id)?.current == option.current) return true
        if (option.id == MODEL_OPTION) return false
        val params = controls.params(sessionId ?: return false, option.id, option.current) ?: return false
        try {
            val response = withTimeoutOrNull(CONFIG_TIMEOUT_MS) { connection.peer.request(SET_CONFIG_OPTION, params) }
            if (response == null) lost(connection, CONFIG_TIMEOUT)
            if (response == null || connection !== current) return false
            mutableState.update { it.copy(controls = it.controls?.updated(response) ?: ChatControls(emptyList(), null, null)) }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            return false
        }
        return state.value.controls?.option(option.id)?.current == option.current
    }

    private suspend fun createTree(source: Place, fresh: Fresh): Place {
        target = ""
        handoff?.destination = ""
        mutableState.update { it.copy(creatingTree = true, fresh = null, place = null) }
        try {
            val created = fresh.created(source, link.fresh(source.freshPath(), fresh.request(source)))
            target = created.key
            handoff?.destination = created.key
            mutableState.update { it.copy(place = created, places = (it.places + created).distinctBy(Place::key)) }
            return created
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            if (failure is ServerError && failure.status in 400..499) {
                target = source.key
                handoff?.destination = source.key
                mutableState.update { it.copy(place = source, fresh = fresh) }
                throw IllegalStateException("Couldn’t create the worktree. Check the branch name and starting point.")
            }
            throw IllegalStateException(UNCERTAIN)
        } finally {
            mutableState.update { it.copy(creatingTree = false) }
        }
    }

    private suspend fun pump(connection: Connection) {
        for (first in connection.frames) {
            var frame: Frame? = first
            var batch = 0
            while (frame != null && current === connection) {
                receive(connection, frame)
                frame = if (++batch < MAX_BATCH) connection.frames.tryReceive().getOrNull() else null
            }
            if (current !== connection) return
            flush()
            drain()
            yield()
        }
    }

    private fun receive(connection: Connection, frame: Frame) {
        when (frame) {
            is Frame.Ended -> lost(connection, frame.reason)
            is Frame.Message -> when (val inbound = connection.peer.receive(frame.json)) {
                null -> Unit
                is Inbound.Notification -> notified(connection, inbound)
                is Inbound.Request -> asked(connection, inbound)
            }
        }
    }

    private fun ours(params: JSONObject): Boolean {
        val id = sessionId
        return id == null || params.text("sessionId") == id
    }

    private fun notified(connection: Connection, notification: Inbound.Notification) {
        val params = notification.params
        if (connection.childSessions && children.receive(notification.method, params)) return
        when (notification.method) {
            SESSION_UPDATE -> if (ours(params)) params.optJSONObject("update")?.let { update ->
                if (update.text("sessionUpdate") == "user_message_chunk") {
                    val id = update.text("messageId")
                    if (id != null && state.value.pending.any { it.messageId == id }) connection.received.add(id)
                }
                when (update.text("sessionUpdate")) {
                    CONFIG_OPTION_UPDATE, CURRENT_MODE_UPDATE -> mutableState.update {
                        it.copy(controls = it.controls?.updated(update) ?: ChatControls.parse(update) ?: it.controls)
                    }
                    else -> transcript.apply(update)
                }
            }
            STRUCTURED_EVENT -> if (ours(params)) transcript.event(params)
            BTW_STARTED, BTW_UPDATE, BTW_ENDED -> if (sessionId != null && params.text("sessionId") == sessionId) {
                side.receive(notification.method, params)
            }
            QUEUE_CHANGED -> if (params.text("sessionId") == sessionId) queueChanged(connection, params)
            TURN_STARTED -> if (ours(params)) {
                val id = params.text("promptId")
                connection.activePrompt = id
                retried(connection)
                connection.admission?.takeIf { it.prompt == id }?.let { accepted(connection, it) }
                state.value.pending.find { it.promptId == id }?.let { connection.received.add(it.messageId) }
                mutableState.update { it.copy(running = true) }
            }
            TURN_ENDED -> if (ours(params)) {
                connection.activePrompt = null
                val failure = params.optJSONObject("error")?.let(RpcError::of)
                transcript.turnEnded(params.text("promptId"), params.text("stopReason"), params.text("error") ?: failure?.message, failure?.refusal)
                mutableState.update { it.copy(running = false, stopping = false) }
            }
            REQUEST_RESOLVED, CANCEL_REQUEST -> RpcId.of(params.opt("requestId"))?.let(::withoutAsk)
            REQUEST_REFUSED -> RpcId.of(params.opt("requestId"))?.let { id ->
                connection.answered.remove(id)
                withoutAsk(id)
                mutableState.update { it.copy(notice = params.text("message") ?: it.notice) }
            }
            QUESTION_RESOLVED -> params.text("requestId")?.let { nativeId ->
                val owner = params.text("sessionId") ?: sessionId
                updateAsks(state.value.asks.filterNot { it is QuestionAsk && it.sessionId == owner && it.nativeId == nativeId })
            }
            MODELS_CHANGED -> if (sessionId == null && models != null) {
                models = ModelCatalog.parse(params) ?: models
                mutableState.update { it.copy(start = it.start?.let { choices.controls(node, models) }) }
            }
            SESSION_DELIVERY -> if (ours(params)) {
                val tone = if (params.text("kind") == STOP_FAILED) NoticeTone.Error else NoticeTone.Info
                transcript.notice("$DELIVERY_NOTICE${newId()}", params.text("message").orEmpty(), tone)
            }
            SESSION_REWOUND -> if (ours(params)) {
                if (!transcript.rewound(params.getString("messageId")) && state.value.phase == Phase.Ready) reconnect()
            }
            REVERT_PENDING -> if (ours(params)) mutableState.update { it.copy(pendingRevert = params.optBoolean("pending")) }
            SESSION_BOUNDARY -> if (ours(params)) when {
                connection.rewriting -> connection.outdated = true
                state.value.phase == Phase.Ready -> reconnect()
                else -> lost(connection, HISTORY_CHANGED)
            }
            SESSION_RENAMED -> if (ours(params)) renamed = params.text("title")
            SESSION_CLOSED -> if (ours(params)) {
                lost(connection, SESSION_GONE)
                retryable = false
            }
            SESSION_HOST_ENDED -> if (ours(params)) lost(connection, HOST_ENDED)
        }
    }

    private fun asked(connection: Connection, request: Inbound.Request) {
        val ask = parseAsk(request)
        if (ask == null) {
            connection.peer.refuse(request.id)
            return
        }
        val owner = if (ask.sessionId == sessionId) null else children.owner(ask.sessionId) ?: return
        val replaced = request.params.optJSONObject("_meta")?.optJSONObject("caudra")?.optBoolean("replaced") == true
        if (replaced && ask.id in connection.answered) {
            connection.peer.respond(ask.id, ask.dismissal)
            return
        }
        if (ask is QuestionAsk && ask.deferred && !ask.docked) {
            withoutAsk(ask.id)
            return
        }
        if (ask is QuestionAsk) {
            val source = request.params.optJSONObject("question")?.optJSONObject("source") != null
            SideForm.from(ask, source)?.let { connection.forms[ask] = it }
        }
        if (owner != null) connection.childAsks[ask] = owner
        updateAsks(state.value.asks.filterNot { it.id == ask.id } + ask)
    }

    private fun withoutAsk(id: RpcId) {
        updateAsks(state.value.asks.filterNot { it.id == id })
    }

    private fun updateAsks(asks: List<Ask>) {
        current?.forms?.keys?.removeAll { it !in asks }
        current?.childAsks?.keys?.removeAll { it !in asks }
        side.about?.let { if (it.ask !== asks.firstOrNull()) side.hide() }
        mutableState.update { it.copy(asks = asks) }
    }

    private fun flush() {
        side.active?.flush()
        children.flush()
        current?.childAsks?.takeIf { it.isNotEmpty() }?.let { owners ->
            val active = state.value.asks.filter { it !in owners || owners[it] == children.owner(it.sessionId) }
            if (active.size != state.value.asks.size) updateAsks(active)
        }
        if (state.value.phase == Phase.Connecting) return
        val title = renamed ?: transcript.title
        val progress = transcript.progress(complete)
        if (!transcript.changed && (title == null || title == state.value.title) && progress === state.value.progress &&
            transcript.prefill === state.value.prefill && transcript.wait == state.value.wait) return
        val entries = if (transcript.changed) transcript.snapshot() else state.value.entries
        mutableState.update { it.copy(entries = entries, title = title ?: it.title, progress = progress, prefill = transcript.prefill, wait = transcript.wait) }
    }

    private suspend fun canTransfer(): Boolean {
        val id = sessionId ?: return false
        val path = "${nodePrefix(host ?: node)}/sessions/held"
        return try {
            withTimeoutOrNull(HOLDER_TIMEOUT_MS) {
                val response = link.request(GET, path)
                withContext(worker) {
                    val held = JSONArray(response)
                    (0 until held.length()).any { index ->
                        val row = held.optJSONObject(index) ?: return@any false
                        row.text("id") == id && row.opt("takeOver") == true
                    }
                }
            } == true
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            false
        }
    }

    private fun lost(connection: Connection?, reason: String, held: Boolean = false) {
        if (connection != null && current !== connection) return
        drop()
        flush()
        mutableState.update {
            it.copy(phase = Phase.Offline(reason, held), asks = emptyList(), running = false, stopping = false, inFlight = null, configuring = false, controls = null, owner = null, start = null)
        }
    }

    private fun row() = sessionId?.let { "$node/$it" }

    private fun drop() {
        val connection = current ?: return
        if (state.value.phase == Phase.Ready) {
            flush()
            row()?.let { chats?.keep(it, state.value.entries) }
        }
        current = null
        children.detach()
        side.disconnect()
        if (connection.admission != null) mutableState.update { it.copy(sending = false, notice = QUEUE_UNKNOWN) }
        connection.peer.close(ConnectionLost(CONNECTION_CLOSED))
        connection.frames.close()
        connection.socket.close(NORMAL_CLOSURE, null)
    }

    private fun reason(failure: Exception): String = failure.message?.takeIf { it.isNotBlank() } ?: UNKNOWN_FAILURE

    private fun baseName(path: String): String = path.trimEnd('/', '\\').substringAfterLast('/').substringAfterLast('\\').ifEmpty { path }
}
