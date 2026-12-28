package ai.caudra.android.chat

import ai.caudra.android.network.EncryptedFile
import android.content.Context
import java.io.IOException
import java.security.GeneralSecurityException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

internal const val MAX_DRAFTS = 64
private const val MAX_SAVED_CHARS = 16 * 1024 * 1024
private const val SAVE_DELAY = 500L

internal enum class DraftProblem(val message: String) {
    Read("Couldn’t open saved drafts. New drafts will last only until the app closes."),
    Write("Couldn’t save your draft. Copy it before closing the app."),
}

internal interface RowFile {
    fun read(): JSONArray
    fun write(rows: JSONArray)
    fun erase()
}

internal class SealedRows(context: Context, name: String) : RowFile {
    private val file = EncryptedFile(context, name)

    override fun read() = file.read()

    override fun write(rows: JSONArray) = file.write(rows)

    override fun erase() {
        file.write(JSONArray())
        try {
            file.retireKey()
        } catch (_: GeneralSecurityException) {
        } catch (_: IOException) {
        }
    }
}

private class SavedDraft(val draft: Draft, val at: Long) {
    val size get() = draft.text.length + draft.files.sumOf { it.name.length + it.data.length }

    fun encode(route: String): JSONObject = JSONObject().put("route", route).put("at", at).put("text", draft.text)
        .put("files", JSONArray(draft.files.map { it.encode() }))

    companion object {
        fun decode(row: JSONObject): Pair<String, SavedDraft> {
            val route = row.getString("route")
            val files = row.getJSONArray("files")
            require(route.isNotEmpty() && files.length() <= MAX_ATTACHMENTS)
            val draft = Draft(row.getString("text"), List(files.length()) { Attachment.decode(files.getJSONObject(it)) })
            require(draft.text.isNotEmpty() || draft.files.isNotEmpty())
            if (draft.files.isNotEmpty()) {
                require(draft.files.distinctBy { it.id }.size == draft.files.size && attachmentError(draft.text, draft.files) == null)
            }
            return route to SavedDraft(draft, row.getLong("at"))
        }
    }
}

internal class DraftStore(private val file: RowFile, io: CoroutineDispatcher = Dispatchers.IO, private val clock: () -> Long = System::currentTimeMillis) {
    private val scope = CoroutineScope(SupervisorJob() + io)
    private val changes = Channel<Unit>(Channel.CONFLATED)
    private val routes = MutableStateFlow<Set<String>?>(null)
    val saved = routes.asStateFlow()
    private val failure = MutableStateFlow<DraftProblem?>(null)
    val problem = failure.asStateFlow()
    private val disk = Any()
    private var drafts: MutableMap<String, SavedDraft>? = null
    private var revision = 0L
    private var written = 0L
    private var forgotten = false

    init {
        scope.launch {
            load()
            while (true) {
                changes.receive()
                delay(SAVE_DELAY)
                save()
            }
        }
    }

    fun load() {
        synchronized(this) { loaded() }
    }

    operator fun get(route: String): Draft? = synchronized(this) { loaded()[route]?.draft }

    operator fun set(route: String, draft: Draft) {
        if (draft.text.isEmpty() && draft.files.isEmpty()) remove(route)
        else change { it.put(route, SavedDraft(draft, clock())); true }
    }

    fun remove(route: String) {
        change(immediate = true) { it.remove(route) != null }
    }

    fun flush() = scope.launch { save() }

    fun forget() {
        scope.cancel()
        synchronized(this) {
            forgotten = true
            drafts = mutableMapOf()
            routes.value = emptySet()
        }
        synchronized(disk) { file.erase() }
    }

    private fun loaded(): MutableMap<String, SavedDraft> = drafts ?: read().also {
        drafts = it
        routes.value = it.keys.toSet()
    }

    private fun read(): MutableMap<String, SavedDraft> {
        val rows = try {
            file.read()
        } catch (_: Exception) {
            failure.value = DraftProblem.Read
            return mutableMapOf()
        }
        return List(rows.length()) { index -> runCatching { SavedDraft.decode(rows.getJSONObject(index)) }.getOrNull() }
            .filterNotNull().toMap(mutableMapOf())
    }

    private fun change(immediate: Boolean = false, edit: (MutableMap<String, SavedDraft>) -> Boolean) {
        synchronized(this) {
            if (forgotten) return
            val current = loaded()
            if (!edit(current)) return
            revision++
            routes.value = current.keys.toSet()
            if (immediate) flush() else changes.trySend(Unit)
        }
    }

    private fun snapshot() = synchronized(this) {
        if (forgotten || failure.value == DraftProblem.Read || revision == written) null
        else revision to drafts.orEmpty().entries.sortedByDescending { it.value.at }.take(MAX_DRAFTS).map { it.key to it.value }
    }

    private fun save() {
        synchronized(disk) {
            val (version, newest) = snapshot() ?: return
            var budget = MAX_SAVED_CHARS
            val rows = newest.filter { (_, saved) -> (saved.size <= budget).also { if (it) budget -= saved.size } }
            try {
                file.write(JSONArray(rows.map { (route, saved) -> saved.encode(route) }))
            } catch (_: Exception) {
                failure.value = DraftProblem.Write
                return
            }
            failure.value = null
            synchronized(this) { written = version }
        }
    }
}

internal object DraftStores {
    private val open = mutableMapOf<String, DraftStore>()

    @Synchronized fun of(context: Context, server: String) = open.getOrPut(server) { DraftStore(file(context, server)) }

    @Synchronized fun forget(context: Context, server: String) {
        open.remove(server)?.forget() ?: file(context, server).erase()
    }

    private fun file(context: Context, server: String) = SealedRows(context.applicationContext, "drafts-$server.v1")
}
