package ai.caudra.android.chat

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject

private const val MAX_CHILDREN = 64
private const val MAX_QUEUED = 16
private const val MAX_READS = 16
private const val MAX_REWRITES = 2
internal const val CHILD_REQUEST_TIMEOUT_MS = 30_000L
private const val DEFAULT_LABEL = "Subagent"
private const val QUEUED = "queued"
private const val REPLACING = "replacing"
private const val STOPPED = "stopped"
private const val NOT_RUNNING = "not_running"
internal const val GUIDANCE_SENT = "Guidance queued for the next step."
internal const val REPLACEMENT_ACCEPTED = "Replacement accepted."
internal const val STOP_ACCEPTED = "Stopping the subagent."
internal const val CHILD_NOT_CONNECTED = "Wait for the session to connect."
internal const val CHILD_CHANGED = "This subagent changed. Check it and try again."
internal const val CHILD_BUSY = "Wait for the last request to this subagent to finish."
internal const val CHILD_ENDED = "This subagent isn’t running."
internal const val CHILD_STOPPING = "This subagent is already stopping."
internal const val GUIDE_UNSUPPORTED = "This server can’t guide subagents."
internal const val GUIDANCE_EMPTY = "Write the guidance first."
internal const val GUIDANCE_TOO_LONG = "Keep guidance under 128 KB."
internal const val CHILD_UNEXPECTED = "The server sent an answer this app doesn’t understand."

internal data class ChildRef(val epoch: Long, val taskId: String, val run: Int)

internal sealed interface ChildAction {
    val ref: ChildRef

    data class Guide(override val ref: ChildRef, val text: String) : ChildAction
    data class Redirect(override val ref: ChildRef, val text: String) : ChildAction
    data class Stop(override val ref: ChildRef) : ChildAction
}

internal sealed interface ChildOutcome {
    data class Done(val message: String) : ChildOutcome
    data class Refused(val reason: String) : ChildOutcome
    data object Lost : ChildOutcome
}

internal data class Child(
    val ref: ChildRef,
    val id: String,
    val sessionId: String,
    val invocationId: String?,
    val label: String,
    val state: ChildState,
    val parentSessionId: String,
    val parentToolCallId: String?,
    val parentPromptId: String?,
    val startedAt: Long?,
    val background: Boolean,
    val activity: String?,
    val result: String?,
    val error: String?,
    val reports: List<String>,
    val entries: List<Entry>,
    val shown: ChildShown,
    val hasEarlier: Boolean,
    val pending: ChildAction?,
    val stopping: Boolean,
    val queuedGuidance: List<String>,
    val canGuide: Boolean,
    val canStop: Boolean,
    val prefill: Prefill? = null,
    val wait: RequestWait? = null,
)

internal fun interface ChildRpc {
    suspend fun request(method: String, params: JSONObject): JSONObject
}

private class Tracked(val id: String, val sessionId: String, var parentSessionId: String, paged: Boolean) {
    val conversation = ChildConversation(paged)
    var run = 0
    var changedAt = 0L
    var invocationId: String? = null
    var label: String? = null
    var state = ChildState.Working
    var parentToolCallId: String? = null
    var parentPromptId: String? = null
    var startedAt: Long? = null
    var background = false
    var activity: String? = null
    var result: String? = null
    var error: String? = null
    var reports = emptyList<String>()
    var pending: ChildAction? = null
    var stopping = false
    var queued = emptyList<ChildGuidance>()
    var reading = false
    var dirty = true
    var shown: Child? = null

    fun newRun(invocation: String?, at: Long) {
        run++
        changedAt = at
        invocationId = invocation
        state = ChildState.Working
        result = null
        error = null
        stopping = false
        queued = emptyList()
        activity = null
        reports = emptyList()
        conversation.restart()
    }

    fun ended() {
        stopping = false
        queued = emptyList()
        conversation.end()
    }
}

internal class ChildWork(private val scope: CoroutineScope, private val unread: (Child) -> Unit = {}) {
    private val published = MutableStateFlow(emptyList<Child>())
    val state: StateFlow<List<Child>> = published.asStateFlow()
    private val children = LinkedHashMap<String, Tracked>()
    private val opened = LinkedHashSet<String>()
    private var epoch = 0L
    private var clock = 0L
    private var rpc: ChildRpc? = null
    private var root: String? = null
    private var features = emptySet<String>()
    private var ready = false
    private var listing = false
    private var dirty = false

    fun attach(rpc: ChildRpc, rootSessionId: String) {
        if (root != rootSessionId) opened.clear()
        epoch++
        this.rpc = rpc
        root = rootSessionId
        ready = false
        listing = false
        features = emptySet()
        children.clear()
        dirty = true
        flush()
    }

    fun ready(features: Collection<String>) {
        if (rpc == null) return
        ready = true
        this.features = features.toSet()
        dirty = true
        refresh()
        children.values.forEach(::touched)
        flush()
    }

    fun detach() {
        epoch++
        rpc = null
        ready = false
        listing = false
        for (child in children.values) {
            child.pending = null
            child.reading = false
            if (child.conversation.reading != null) child.conversation.readFailed()
            child.dirty = true
        }
        dirty = true
        flush()
    }

    fun owner(sessionId: String): ChildRef? {
        val id = childOf(root ?: return null, sessionId) ?: return null
        return children[id]?.takeIf { rpc != null && it.state == ChildState.Working }?.let(::ref)
    }

    fun receive(method: String, params: JSONObject): Boolean {
        val root = root ?: return method in SUBAGENT_METHODS
        when (method) {
            in SUBAGENT_METHODS -> if (params.text("sessionId") == root) subagent(root, method, params)
            SESSION_UPDATE, STRUCTURED_EVENT -> {
                val sessionId = params.text("sessionId") ?: return false
                if (sessionId == root) return method == STRUCTURED_EVENT && rootEvent(params)
                val child = childOf(root, sessionId)?.let(children::get) ?: return childOf(root, sessionId) != null
                if (method == SESSION_UPDATE) {
                    val update = params.optJSONObject("update") ?: return true
                    child.conversation.live(update)
                    if (update.text("sessionUpdate") == "user_message_chunk") tookGuidance(child, blockText(update.optJSONObject("content")))
                } else {
                    child.conversation.liveEvent(params)
                }
                touched(child)
            }
            else -> return false
        }
        return true
    }

    fun flush() {
        if (!dirty) return
        dirty = false
        published.value = children.values.map(::snapshot)
    }

    fun refresh() {
        val rpc = rpc ?: return
        val root = root ?: return
        if (!ready || listing || LIST_FEATURE !in features) return
        listing = true
        val epoch = epoch
        val asked = ++clock
        scope.launch {
            val answer = try {
                request(rpc, TASK_LIST, listParams(root))
            } finally {
                if (epoch == this@ChildWork.epoch) listing = false
            }
            if (epoch != this@ChildWork.epoch) return@launch
            answer?.let { listed(root, ChildTask.list(it), asked) }
            flush()
        }
    }

    fun open(taskId: String) {
        opened += taskId
        children[taskId]?.let(::read)
        flush()
    }

    fun close(taskId: String) {
        opened -= taskId
    }

    fun earlier(taskId: String) {
        val child = children[taskId] ?: return
        child.conversation.askEarlier()
        touched(child)
        flush()
    }

    fun retry(taskId: String) {
        val child = children[taskId] ?: return
        child.conversation.retry()
        touched(child)
        flush()
    }

    fun refusal(action: ChildAction): String? {
        val child = children[action.ref.taskId]
        return when {
            rpc == null || !ready -> CHILD_NOT_CONNECTED
            child == null || action.ref != ref(child) -> CHILD_CHANGED
            child.pending != null -> CHILD_BUSY
            child.state != ChildState.Working -> CHILD_ENDED
            child.stopping -> CHILD_STOPPING
            action is ChildAction.Stop -> null
            GUIDE_FEATURE !in features -> GUIDE_UNSUPPORTED
            guidance(action).isBlank() -> GUIDANCE_EMPTY
            guidance(action).toByteArray().size > MAX_GUIDANCE_BYTES -> GUIDANCE_TOO_LONG
            else -> null
        }
    }

    suspend fun perform(action: ChildAction): ChildOutcome {
        refusal(action)?.let { return ChildOutcome.Refused(it) }
        val child = children.getValue(action.ref.taskId)
        val rpc = rpc ?: return ChildOutcome.Lost
        val root = root ?: return ChildOutcome.Lost
        val (method, params) = when (action) {
            is ChildAction.Stop -> SUBAGENT_CANCEL to cancelParams(root, child.id)
            else -> TASK_GUIDE to guideParams(root, child.id, guidance(action), action is ChildAction.Redirect)
        }
        child.pending = action
        touched(child)
        flush()
        val answer = try {
            withTimeoutOrNull(CHILD_REQUEST_TIMEOUT_MS) { rpc.request(method, params) }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (refused: RpcError) {
            refused
        } catch (_: Exception) {
            null
        } finally {
            if (child.pending === action) {
                child.pending = null
                touched(child)
                flush()
            }
        }
        if (action.ref != ref(child) || children[child.id] !== child) return ChildOutcome.Lost
        val outcome = when (answer) {
            is RpcError -> ChildOutcome.Refused(answer.message?.let { visible(it, TEXT_LIMIT) } ?: CHILD_UNEXPECTED)
            is JSONObject -> outcome(child, action, answer)
            else -> ChildOutcome.Lost
        }
        flush()
        return outcome
    }

    private fun outcome(child: Tracked, action: ChildAction, answer: JSONObject): ChildOutcome = when (action) {
        is ChildAction.Stop -> when (answer.text("outcome")) {
            STOPPED -> {
                if (child.state == ChildState.Working && action.ref == ref(child)) {
                    child.stopping = true
                    touched(child)
                }
                ChildOutcome.Done(STOP_ACCEPTED)
            }
            NOT_RUNNING -> ChildOutcome.Refused(CHILD_ENDED)
            else -> ChildOutcome.Refused(CHILD_UNEXPECTED)
        }
        is ChildAction.Guide, is ChildAction.Redirect -> {
            val expected = if (action is ChildAction.Redirect) REPLACING else QUEUED
            if (answer.text("taskId") == child.id && answer.text("guidance") == expected) {
                ChildOutcome.Done(if (action is ChildAction.Redirect) REPLACEMENT_ACCEPTED else GUIDANCE_SENT)
            } else {
                ChildOutcome.Refused(CHILD_UNEXPECTED)
            }
        }
    }

    private fun guidance(action: ChildAction): String = when (action) {
        is ChildAction.Guide -> action.text
        is ChildAction.Redirect -> action.text
        is ChildAction.Stop -> ""
    }

    private suspend fun request(rpc: ChildRpc, method: String, params: JSONObject): JSONObject? = try {
        withTimeoutOrNull(CHILD_REQUEST_TIMEOUT_MS) { rpc.request(method, params) }
    } catch (cancelled: CancellationException) {
        throw cancelled
    } catch (_: Exception) {
        null
    }

    private fun ref(child: Tracked) = ChildRef(epoch, child.id, child.run)

    private fun touched(child: Tracked) {
        child.dirty = true
        dirty = true
        read(child)
    }

    private fun track(taskId: String, root: String, parentSessionId: String, paged: Boolean): Tracked? {
        children[taskId]?.let { return it }
        if (children.size >= MAX_CHILDREN) {
            val evicted = children.values.firstOrNull { it.state != ChildState.Working && it.id !in opened } ?: return null
            children.remove(evicted.id)
        }
        return Tracked(taskId, childSession(root, taskId), parentSessionId, paged).also {
            it.changedAt = ++clock
            children[taskId] = it
            dirty = true
        }
    }

    private fun subagent(root: String, method: String, params: JSONObject) {
        if (method == SUBAGENT_SPAWNED) {
            val spawned = ChildSpawned.parse(root, params) ?: return
            val known = children[spawned.taskId]
            val child = known ?: track(spawned.taskId, root, spawned.parentSessionId, paged = !ready) ?: return
            if (known != null && known.state != ChildState.Working) known.newRun(null, ++clock)
            child.parentSessionId = spawned.parentSessionId
            child.parentToolCallId = spawned.parentToolCallId ?: child.parentToolCallId
            child.parentPromptId = spawned.parentPromptId ?: child.parentPromptId
            child.label = spawned.label ?: child.label
            child.startedAt = spawned.startedAt ?: child.startedAt
            touched(child)
            return
        }
        val child = params.text("subagentId")?.let(children::get) ?: return
        if (method == SUBAGENT_PROGRESS) {
            if (child.state != ChildState.Working) return
            child.activity = params.childActivity() ?: child.activity
        } else {
            val finished = ChildFinished.parse(params)
            if (child.queued.isNotEmpty()) unread(snapshot(child))
            child.state = finished.state
            child.error = finished.error
            child.result = finished.output ?: child.result
            child.ended()
        }
        touched(child)
    }

    private fun rootEvent(params: JSONObject): Boolean {
        val event = params.optJSONObject("event") ?: return false
        when (event.text("type")) {
            TASK_SAVED -> {
                val save = ChildSave.parse(event) ?: return true
                val child = children[save.taskId] ?: return true
                if (child.invocationId != save.invocationId) {
                    if (child.invocationId != null) child.run++
                    child.changedAt = ++clock
                }
                child.invocationId = save.invocationId
                child.conversation.save(save)
                touched(child)
            }
            GUIDANCE_QUEUED -> {
                val queued = ChildGuidance.parse(event) ?: return true
                val child = children[queued.taskId]?.takeIf { it.state == ChildState.Working } ?: return true
                child.queued = (child.queued.filter { it.id != queued.superseded && it.id != queued.id } + queued).takeLast(MAX_QUEUED)
                touched(child)
            }
            else -> return false
        }
        return true
    }

    private fun tookGuidance(child: Tracked, text: String) {
        val taken = child.queued.indexOfFirst { text.contains(it.text) }
        if (taken >= 0) child.queued = child.queued.filterIndexed { index, _ -> index != taken }
    }

    private fun listed(root: String, tasks: List<ChildTask>, asked: Long) {
        val sessions = tasks.associate { it.invocationId to childSession(root, it.taskId) }
        for (task in tasks) {
            val parent = when (val owner = task.owner) {
                ChildOwner.Main -> root
                is ChildOwner.Delegated -> sessions[owner.invocationId]?.takeIf { it != childSession(root, task.taskId) } ?: continue
            }
            val known = children[task.taskId]
            if (known != null && known.changedAt > asked) continue
            val child = known ?: track(task.taskId, root, parent, paged = true) ?: continue
            val previous = child.invocationId
            if (previous != null && previous != task.invocationId) child.newRun(task.invocationId, child.changedAt)
            child.invocationId = task.invocationId
            if (child.state == ChildState.Working) {
                child.state = task.state
                if (task.state != ChildState.Working) child.ended() else if (task.cancelling) child.stopping = true
            }
            child.label = child.label ?: task.label
            child.background = task.background
            child.parentToolCallId = child.parentToolCallId ?: task.callId
            child.startedAt = child.startedAt ?: task.startedAt
            child.result = child.result ?: task.result
            child.error = child.error ?: task.error
            child.reports = task.reports
            touched(child)
        }
    }

    private fun read(child: Tracked) {
        val rpc = rpc ?: return
        val root = root ?: return
        if (child.reading || !ready || child.id !in opened || TAIL_FEATURE !in features) return
        val conversation = child.conversation
        val epoch = epoch
        child.reading = true
        scope.launch {
            var rewrites = 0
            try {
                repeat(MAX_READS) {
                    if (epoch != this@ChildWork.epoch || children[child.id] !== child || child.id !in opened) return@launch
                    val read = conversation.nextRead(child.invocationId) ?: return@launch
                    conversation.start(read)
                    val generation = conversation.generation
                    val answer = request(rpc, TASK_TRANSCRIPT, read.params(root, child.id))
                    if (epoch != this@ChildWork.epoch || children[child.id] !== child) return@launch
                    if (conversation.generation == generation && conversation.reading === read) {
                        val page = answer?.let { ChildPage.parse(child.id, it) }
                        val applied = page != null && conversation.page(read, page)
                        if (page == null) conversation.readFailed()
                        if (!applied && page != null && ++rewrites >= MAX_REWRITES && conversation.reading == null) conversation.readFailed()
                    }
                    child.dirty = true
                    dirty = true
                    flush()
                }
            } finally {
                if (epoch == this@ChildWork.epoch && children[child.id] === child) child.reading = false
            }
        }
    }

    private fun snapshot(child: Tracked): Child {
        val cached = child.shown
        val conversation = child.conversation
        if (cached != null && !child.dirty && !conversation.changed && cached.ref.epoch == epoch) return cached
        val working = ready && child.state == ChildState.Working && child.pending == null && !child.stopping
        val liveOnly = ready && TAIL_FEATURE !in features
        val entries = conversation.entries(liveOnly)
        return Child(
            ref = ref(child),
            id = child.id,
            sessionId = child.sessionId,
            invocationId = child.invocationId,
            label = child.label ?: DEFAULT_LABEL,
            state = child.state,
            parentSessionId = child.parentSessionId,
            parentToolCallId = child.parentToolCallId,
            parentPromptId = child.parentPromptId,
            startedAt = child.startedAt,
            background = child.background,
            activity = child.activity.takeIf { child.state == ChildState.Working },
            result = child.result,
            error = child.error,
            reports = child.reports,
            entries = entries,
            shown = if (liveOnly && entries.isEmpty()) ChildShown.Empty else conversation.shown(entries),
            hasEarlier = conversation.hasEarlier,
            pending = child.pending,
            stopping = child.stopping,
            queuedGuidance = child.queued.mapNotNull { visible(it.text, TEXT_LIMIT, multiline = true) },
            canGuide = working && GUIDE_FEATURE in features,
            canStop = working,
            prefill = conversation.prefill,
            wait = conversation.wait,
        ).also {
            child.shown = it
            child.dirty = false
            conversation.published()
        }
    }
}
