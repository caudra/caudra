package ai.caudra.android.share

import ai.caudra.android.HubState
import ai.caudra.android.chat.ATTACHMENTS_TOO_LARGE
import ai.caudra.android.chat.AttachmentException
import ai.caudra.android.chat.Draft
import ai.caudra.android.chat.MAX_ATTACHMENTS
import ai.caudra.android.chat.MAX_ATTACHMENT_BYTES
import ai.caudra.android.chat.UNSUPPORTED_FILE
import ai.caudra.android.chat.attachmentError
import ai.caudra.android.chat.nodePrefix
import ai.caudra.android.chat.pathSegment
import ai.caudra.android.chat.sharedAttachment
import ai.caudra.android.files.ROOT
import ai.caudra.android.files.safePath
import ai.caudra.android.files.workbenchId
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerError
import ai.caudra.android.network.Session
import ai.caudra.android.shortcutSession
import ai.caudra.android.workspace.Place
import ai.caudra.android.workspace.available
import android.content.Context
import android.content.Intent
import android.widget.Toast
import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject

private const val UNREADABLE = "Couldn’t read this share. Try sharing again from the original app."
private const val CHANGED = "This checkout changed. Choose a folder again."
private const val UNCERTAIN = "Check the folder before trying again. The computer didn’t confirm the upload."
private const val EXISTS = "A file with this name already exists. Rename it or choose another folder."

internal sealed interface ShareState {
    data object Reading : ShareState
    data class Failure(val message: String) : ShareState
    data class Ready(val batch: SharedBatch, val draft: Draft?, val reason: String?, val target: String? = null) : ShareState
    data class Uploading(val server: Server, val place: Place, val paths: List<String>, val text: String, val completed: Int, val error: String? = null) : ShareState {
        val running get() = error == null && completed < paths.size
        fun references() = Draft(listOf(text, paths.take(completed).joinToString("\n")).filter(String::isNotBlank).joinToString("\n\n"))
    }
}

internal sealed interface DirectShare {
    data object Waiting : DirectShare
    data object Unavailable : DirectShare
    data class Chat(val session: Session) : DirectShare
}

internal fun HubState.directShare(ready: ShareState.Ready): DirectShare? {
    val target = ready.target ?: return null
    return when {
        ready.draft == null || offline -> DirectShare.Unavailable
        sessions == null -> DirectShare.Waiting
        else -> shortcutSession(target)?.let(DirectShare::Chat) ?: DirectShare.Unavailable
    }
}

internal fun mergeShare(current: Draft, shared: Draft): Draft {
    val next = Draft(listOf(current.text, shared.text).filter(String::isNotEmpty).joinToString("\n\n"), current.files + shared.files)
    attachmentError(next.text, next.files)?.let { throw AttachmentException(it) }
    return next
}

internal fun uploadPaths(directory: String, names: List<String>): List<String> {
    require(directory == ROOT || safePath(directory))
    require(names.isNotEmpty() && names.map { it.lowercase() }.distinct().size == names.size)
    return names.map { name ->
        require(safeFileName(name) && safePath(name) && '/' !in name)
        if (directory == ROOT) name else "$directory/$name"
    }
}

internal fun uploadConflict(reply: String): String? {
    val result = JSONObject(reply)
    val existing = result.getJSONArray("existing")
    val blocked = result.getJSONArray("blocked")
    return when {
        blocked.length() != 0 -> "This folder can’t accept one or more files. Choose another folder."
        existing.length() != 0 -> EXISTS
        else -> null
    }
}

private fun prepare(batch: SharedBatch): ShareState.Ready {
    if (batch.files.size > MAX_ATTACHMENTS || batch.files.sumOf { it.size } > MAX_ATTACHMENT_BYTES) {
        return ShareState.Ready(batch, null, ATTACHMENTS_TOO_LARGE)
    }
    return try {
        val draft = Draft(batch.text, batch.files.map { sharedAttachment(it.name, it.file) })
        val problem = attachmentError(draft.text, draft.files)
        ShareState.Ready(batch, draft.takeIf { problem == null && it.sendable }, problem)
    } catch (failure: AttachmentException) {
        val reason = if (failure.message == UNSUPPORTED_FILE) "Chat accepts images, PDFs and UTF-8 text files." else failure.message
        ShareState.Ready(batch, null, reason)
    } catch (_: IllegalArgumentException) {
        ShareState.Ready(batch, null, "The image can’t be previewed safely.")
    }
}

internal class Shares(private val context: Context, private val scope: CoroutineScope) {
    private val reader = ShareReader(context)
    private val cleanup = scope.async(Dispatchers.IO) { reader.cleanup() }
    private val mutable = MutableStateFlow<ShareState?>(null)
    val state = mutable.asStateFlow()
    val active get() = state.value != null
    private var operation: Job? = null
    private var batch: SharedBatch? = null
    var picker = SharePicker()
        private set

    fun resetPicker() { picker = SharePicker() }

    fun receive(intent: Intent, target: String?) {
        if (active) {
            Toast.makeText(context, "Finish the current share, then share again.", Toast.LENGTH_LONG).show()
            return
        }
        mutable.value = ShareState.Reading
        operation = scope.launch {
            try {
                cleanup.await()
                val staged = reader.read(intent)
                batch = staged
                mutable.value = withContext(Dispatchers.IO) { prepare(staged) }.copy(target = target)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                mutable.value = ShareState.Failure((failure as? ShareError)?.message ?: UNREADABLE)
            }
        }
    }

    fun upload(client: ServerClient, server: Server, place: Place, directory: String, names: List<String>) {
        val ready = state.value as? ShareState.Ready ?: return
        val files = ready.batch.files
        if (files.size != names.size) return
        val paths = uploadPaths(directory, names)
        val base = "${nodePrefix(place.node)}/worktrees/${pathSegment(requireNotNull(place.workbenchId()))}/upload"
        var progress = ShareState.Uploading(server, place, paths, ready.batch.text, 0)
        picker = SharePicker().also { it.offerChat = picker.offerChat }
        mutable.value = progress
        operation = scope.launch {
            suspend fun verify() {
                if (!place.available { client.request(server, "GET", it) }) throw ShareError(CHANGED)
            }
            try {
                verify()
                val check = client.request(server, "POST", "$base/check", JSONObject().put("paths", JSONArray(paths)))
                uploadConflict(check)?.let { throw ShareError(it) }
                files.forEachIndexed { index, file ->
                    verify()
                    client.upload(server, "$base?path=${pathSegment(paths[index])}&replace=false", file.file, file.size)
                    progress = progress.copy(completed = index + 1)
                    mutable.value = progress
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                val message = when {
                    failure is ShareError -> failure.message
                    failure is ServerError && failure.status == 409 -> EXISTS
                    failure is ServerError && failure.status == 413 -> "This file exceeds the computer’s upload limit."
                    else -> UNCERTAIN
                }
                mutable.value = progress.copy(error = message ?: UNCERTAIN)
            }
        }
    }

    fun chooseAgain() {
        val upload = state.value as? ShareState.Uploading ?: return
        if (upload.error == null || upload.completed != 0) return
        val staged = batch ?: return
        mutable.value = ShareState.Reading
        operation = scope.launch {
            mutable.value = try {
                withContext(Dispatchers.IO) { prepare(staged) }
            } catch (_: IOException) {
                ShareState.Failure(UNREADABLE)
            }
        }
    }

    fun chooseDestination() {
        val ready = state.value as? ShareState.Ready ?: return
        mutable.value = ready.copy(target = null)
    }

    fun forget(server: Server) {
        if ((state.value as? ShareState.Uploading)?.server == server) close()
    }

    fun close() {
        operation?.cancel()
        batch?.close()
        batch = null
        resetPicker()
        mutable.value = null
    }
}
