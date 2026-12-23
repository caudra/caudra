package ai.caudra.android.computers

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/** How a call that starts a turn went. `unclear` tells that the turn may run although the answer never came. */
internal open class TurnForm {
    var prompt by mutableStateOf("")
    var model by mutableStateOf<ModelKey?>(null)
    var tools by mutableStateOf(ToolAccess.ReadOnly)
    var servers by mutableStateOf(emptySet<String>())
    var busy by mutableStateOf(false)
    var refusal by mutableStateOf<Refusal?>(null)
    val unclear get() = refusal?.answered == false

    /** The chosen model, else the one the session last used, else the first allowed. */
    fun selection(access: ModelAccess, last: String? = null): ModelKey? = access.models.map { it.key }.let { keys ->
        keys.firstOrNull { it == model } ?: keys.firstOrNull { it.model == last } ?: keys.firstOrNull()
    }
}

internal class NewSessionForm(retention: Retention) : TurnForm() {
    var folder by mutableStateOf("")
    var retention by mutableStateOf(retention)
    val directory get() = folderOf(folder)
}

/** A session as the app shows it. `entry` is null for one the hub keeps no copy of. */
internal class OpenSession(val session: String, servers: Set<String>) {
    val form = TurnForm().also { it.servers = servers }
    var entry by mutableStateOf<SessionEntry?>(null)
    var transcript by mutableStateOf<Transcript?>(null)
    var refusal by mutableStateOf<Refusal?>(null)
    var deleteRefusal by mutableStateOf<Refusal?>(null)
    var stopRefusal by mutableStateOf<Refusal?>(null)
    /** The copy's revision when the turn shown now began. */
    var began by mutableStateOf<Long?>(null)
    var pages = 1
}

/** `refusal` is null while the hub answers. */
internal data class Reply(val refusal: Refusal? = null)

/** The sessions of computer `id`: the hub's copies, and the one turn the app follows. `picks` holds the MCP servers each
 * session was last sent. */
internal class SessionsControl(
    private val id: String, private val api: ComputersApi, private val host: () -> String?, private val scope: CoroutineScope,
    private val picks: MutableMap<String, Set<String>>, private val started: (session: String) -> Unit,
) {
    var sessions by mutableStateOf<List<SessionEntry>?>(null)
        private set
    private var answering by mutableStateOf(emptyList<String>())
    var more by mutableStateOf(false)
        private set
    var refusal by mutableStateOf<Refusal?>(null)
        private set
    var opened by mutableStateOf<OpenSession?>(null)
        private set
    var draft by mutableStateOf<NewSessionForm?>(null)
        private set
    /** By approval, the person's answer to it. */
    val replies = mutableStateMapOf<String, Reply>()
    val follower = TurnFollower({ api.watch(named(), id, it.session, it.started, it.revision, it.next) }, ::turnBegan, ::turnEnded)
    private var pages = 1
    private val known = mutableMapOf<String, OpenSession>()
    private val endedMeanwhile = mutableSetOf<String>()
    private val reader = Reader(scope, ::read)
    private val transcriptReader = Reader(scope, ::readCopy)
    private var following: Job? = null

    private fun named() = requireNotNull(host())

    fun turnOf(session: String): LiveTurn? = follower.turn?.takeIf { it.session == session }

    fun isAnswering(session: String) = session in answering || turnOf(session)?.running == true

    /** The sessions that answer now and have no copy on the hub. */
    val unlisted get() = answering.filter { session -> sessions.orEmpty().none { it.session == session } }

    fun refresh() {
        reader.ask()
        if (following?.isActive != true) following = scope.launch { follower.run() }
    }

    fun rest() {
        reader.stop()
        transcriptReader.stop()
        following?.cancel()
        following = null
    }

    fun older() {
        pages++
        reader.ask()
    }

    private suspend fun read() {
        val machine = host() ?: return
        endedMeanwhile.clear()
        refusal = refused {
            val found = readSessions(pages) { api.sessions(machine, id, it) }
            sessions = found.sessions
            more = found.more
            answering = found.answering - endedMeanwhile
        }
        opened?.let(::settle)
    }

    /** Joins what the list says of the open session: its copy, and a turn that runs in it. */
    private fun settle(open: OpenSession) {
        sessions?.let { all -> open.entry = all.firstOrNull { it.session == open.session } ?: open.entry }
        if (open.session in answering && !open.form.busy && turnOf(open.session)?.running != true) follower.attach(open.session)
        if (open.entry != null) transcriptReader.ask()
    }

    private suspend fun readCopy() {
        val open = opened ?: return
        val entry = open.entry ?: return
        val machine = host() ?: return
        open.refusal = refused {
            val copy = readTranscript(open.pages) { api.transcript(machine, id, entry, it) }
            open.transcript = copy
            if (open.began == null && turnOf(open.session)?.running == true) open.began = copy.revision
        }
    }

    private fun turnBegan() {
        val session = follower.turn?.session ?: return
        endedMeanwhile -= session
        replies.clear()
        known[session]?.let { it.began = it.transcript?.revision }
    }

    private fun turnEnded(session: String) {
        endedMeanwhile += session
        answering = answering - session
        reader.ask()
    }

    /** Shows `session`, or none. */
    fun open(session: String?) {
        if (opened?.session == session) return
        opened = session?.let { known.getOrPut(it) { OpenSession(it, picks[it].orEmpty()) } }
        opened?.let(::settle)
    }

    fun moreMessages(open: OpenSession) {
        open.pages++
        transcriptReader.ask()
    }

    fun compose(access: ModelAccess) {
        if (draft == null) draft = NewSessionForm(access.retention)
    }

    fun start(target: SessionTarget, access: ModelAccess, form: NewSessionForm) {
        val directory = form.directory ?: return
        val key = form.selection(access) ?: return
        ask(form) { prompt ->
            val view = api.start(target, directory, form.retention, TurnRequest(key, form.tools, form.servers, prompt))
            picks[view.session] = form.servers
            follower.follow(view, prompt)
            if (draft === form) draft = null
            started(view.session)
        }
    }

    fun resume(target: SessionTarget, access: ModelAccess, open: OpenSession) {
        val key = open.form.selection(access, open.entry?.model) ?: return
        if (isAnswering(open.session)) return
        ask(open.form) { prompt ->
            picks[open.session] = open.form.servers
            follower.follow(api.resume(target, open.session, TurnRequest(key, open.form.tools, open.form.servers, prompt)), prompt)
            open.form.prompt = ""
        }
    }

    /** Sends a prompt once. After a failure only the person sends it again. */
    private fun ask(form: TurnForm, send: suspend (prompt: String) -> Unit) {
        if (form.busy || form.prompt.isBlank()) return
        form.busy = true
        form.refusal = null
        scope.launch {
            try {
                form.refusal = refused { send(form.prompt) }
            } finally {
                form.busy = false
                reader.ask()
            }
        }
    }

    fun reply(ask: String, answer: Approval) {
        val session = follower.turn?.session ?: return
        if (replies[ask]?.refusal == null && ask in replies) return
        replies[ask] = Reply()
        scope.launch {
            refused { api.answer(named(), id, session, ask, answer) }?.let { replies[ask] = Reply(it) }
        }
    }

    fun stop(open: OpenSession) {
        open.stopRefusal = null
        scope.launch { open.stopRefusal = refused { api.cancel(named(), id, open.session) } }
    }

    /** Deletes the hub's copy, then calls `gone`. */
    fun delete(open: OpenSession, gone: () -> Unit) {
        val entry = open.entry ?: return
        open.deleteRefusal = null
        scope.launch {
            open.deleteRefusal = refused { api.deleteCopy(named(), id, entry) }
            if (open.deleteRefusal != null) return@launch
            sessions = sessions?.filterNot { it.session == entry.session && it.enrollment == entry.enrollment }
            known.remove(open.session)
            if (opened === open) gone()
            reader.ask()
        }
    }
}
