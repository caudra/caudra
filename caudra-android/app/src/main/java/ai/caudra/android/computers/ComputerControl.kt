package ai.caudra.android.computers

import ai.caudra.android.chat.SELF_NODE
import ai.caudra.android.review.Load
import ai.caudra.android.review.load
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

private const val DOWNLOAD_POLL_MS = 1_000L

/** What the person fills in to choose models and limits. `draft` is null until they change something. */
internal class AccessForm {
    var choices by mutableStateOf<Load<List<ModelChoice>>>(Load.Loading)
    var draft by mutableStateOf<AccessDraft?>(null)
    var busy by mutableStateOf(false)
    var refusal by mutableStateOf<Refusal?>(null)
}

/** Caudra inside computer `id` of machine `node`: whether it is on, its build, the models it may use, its sessions. */
internal class ComputerControl(
    val node: String, val id: String, private val api: ComputersApi, private val computers: ComputersModel, private val scope: CoroutineScope,
) {
    var status by mutableStateOf<NodeStatus?>(null)
        private set
    var funding by mutableStateOf<Funding?>(null)
        private set
    var statusRefusal by mutableStateOf<Refusal?>(null)
        private set
    /** The builds on the machine that holds the computer. */
    var builds by mutableStateOf<NodeBuilds?>(null)
        private set
    /** The hub's own builds, for a computer of a linked machine. */
    var hubBuilds by mutableStateOf<NodeBuilds?>(null)
        private set
    var buildsRefusal by mutableStateOf<Refusal?>(null)
        private set
    var downloadRefusal by mutableStateOf<Refusal?>(null)
        private set
    var busy by mutableStateOf(false)
        private set
    var refusal by mutableStateOf<Refusal?>(null)
        private set
    var access by mutableStateOf<AccessForm?>(null)
        private set
    /** The MCP servers set up in the computer, none while it does not tell them. */
    var servers by mutableStateOf(emptyList<String>())
        private set
    val sessions = SessionsControl(id, api, { host }, scope, computers.picks) { session ->
        if (shows(Page.NewSession)) computers.show(Page.Session, session)
    }
    /** Whether the machine that holds the computer told its builds when last asked. */
    private var told by mutableStateOf(true)
    private var awake = false
    private val statusReader = Reader(scope, ::readStatus)
    private val buildsReader = Reader(scope, ::readBuilds)

    val computer get() = computers.computer(node, id)
    val build get() = builds?.let { readyBuild(it, hubBuilds) }
    /** Whether the linked machine that holds the computer does not let this hub reach it. */
    val unreached get() = node != SELF_NODE && !told && status?.phase != NodePhase.Connected

    /** The ID the hub's session calls name the machine by, which for its own computers is the hub's. */
    private val host get() = if (node == SELF_NODE) status?.hub ?: computers.hubId else node

    private fun shows(page: Page) = computers.control === this && computers.route?.page == page

    /** What a turn starts in, null while the computer is not connected. */
    val target: SessionTarget? get() = status?.let { now ->
        if (now.phase != NodePhase.Connected || now.enrollment == null || now.boot == null || !computers.machine(node).online) return null
        SessionTarget(host ?: return null, id, now.enrollment, now.boot)
    }

    /** Reads and follows until `rest`. */
    fun wake() {
        awake = true
        refresh()
    }

    fun refresh() {
        if (!awake) return
        if (computers.machine(node).online) {
            statusReader.ask()
            buildsReader.ask()
        }
        sessions.refresh()
    }

    /** Stops reading and following. Actions go on. */
    fun rest() {
        awake = false
        statusReader.stop()
        buildsReader.stop()
        sessions.rest()
    }

    private suspend fun readStatus() {
        statusRefusal = refused {
            val told = api.status(node, id)
            val enrollment = told.enrollment.takeIf { told.phase == NodePhase.Connected }
            val nameless = host == null
            try {
                funding = enrollment?.let { api.funding(if (node == SELF_NODE) told.hub else node, id, it) }
            } finally {
                status = told
            }
            if (nameless) sessions.refresh()
        }
    }

    suspend fun readServers() {
        val computer = target ?: return
        if (refused { servers = api.servers(computer) } != null) servers = emptyList()
    }

    private suspend fun readBuilds() {
        do {
            var answered = false
            buildsRefusal = refused {
                val here = api.builds(node, false)
                answered = true
                hubBuilds = if (node == SELF_NODE) null else api.builds(SELF_NODE, false)
                builds = here
            }
            told = answered
            val downloading = buildsRefusal == null && builds?.download is Download.Running
            if (downloading) delay(DOWNLOAD_POLL_MS)
        } while (downloading)
    }

    /** Fetches the build on the computer's machine, which the person agreed to. */
    fun download() {
        scope.launch {
            downloadRefusal = refused { api.builds(node, true) }
            if (awake) buildsReader.ask()
        }
    }

    private fun act(change: suspend () -> Refusal?) {
        if (busy) return
        busy = true
        refusal = null
        scope.launch {
            try {
                refusal = change()
            } finally {
                busy = false
                refresh()
            }
        }
    }

    /** Lets the computer run Caudra and starts it, so the build is installed. One that is up stops first, and starts
     * again when the hub refuses. */
    fun turnOn() {
        val archive = build ?: return
        act {
            val seen = computer ?: return@act Refusal(NOT_LISTED)
            var stopped = seen
            if (seen.up) refused { stopped = computers.stop(node, seen) }?.let { return@act it }
            if (stopped.id != id || stopped.lifecycle == null) return@act Refusal(NOT_LISTED)
            val refused = refused { api.enable(node, stopped, archive) }
            if (refused != null && !seen.up) return@act refused
            val started = refused { computers.start(node, stopped) }
            refused ?: started
        }
    }

    fun turnOff() {
        val enrollment = status?.enrollment ?: return
        act { refused { api.disable(node, id, enrollment) } }
    }

    fun update() {
        val archive = build ?: return
        val enrollment = status?.enrollment ?: return
        val seen = computer?.takeIf { it.lifecycle != null } ?: return
        act { refused { api.update(node, seen, enrollment, archive) } }
    }

    /** Starts the computer, after stopping one that is up. */
    fun restart() = act {
        refused {
            val seen = computer ?: return@act Refusal(NOT_LISTED)
            computers.start(node, if (seen.up) computers.stop(node, seen) else seen)
        }
    }

    fun chooseModels() {
        val form = AccessForm()
        access = form
        computers.show(Page.Access)
        readModels(form)
    }

    fun readModels(form: AccessForm) {
        form.choices = Load.Loading
        scope.launch { form.choices = load { api.models() } }
    }

    /** Allows what the form says, or nothing any more when `next` is null. */
    fun allow(form: AccessForm, next: ModelAccess?) {
        val review = funding?.review ?: return
        if (form.busy) return
        form.busy = true
        form.refusal = null
        scope.launch {
            try {
                form.refusal = refused { funding = api.allow(review, next) }
                if (form.refusal == null && access === form && shows(Page.Access)) computers.show(Page.Computer)
            } finally {
                form.busy = false
                refresh()
            }
        }
    }
}
