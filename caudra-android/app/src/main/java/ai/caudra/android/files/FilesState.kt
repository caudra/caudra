package ai.caudra.android.files

import ai.caudra.android.review.Load
import ai.caudra.android.review.failure
import ai.caudra.android.review.load
import ai.caudra.android.review.value
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.text.TextRange
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewmodel.initializer
import androidx.lifecycle.viewmodel.viewModelFactory
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

private const val BINARY = "This file is not text, so it does not open in the editor."
private const val TOO_LARGE = "This file is too large to edit on a phone."

internal sealed interface FileState {
    data object Reading : FileState
    data object Ready : FileState
    data class Refused(val message: String, val retry: Boolean = false) : FileState
}

internal class OpenFile(val entry: Entry) {
    var scroll = ScrollState(0)
        private set
    var text by mutableStateOf(TextFieldState())
        private set
    var state by mutableStateOf<FileState>(FileState.Reading)
    var saving by mutableStateOf(false)
    var conflict by mutableStateOf(false)
    var error by mutableStateOf<String?>(null)
    internal var base by mutableStateOf("")
    internal var hash = ""
    internal var reading: Job? = null
    val dirty by derivedStateOf { state == FileState.Ready && !base.contentEquals(text.text) }

    fun fill(contents: String) {
        scroll = ScrollState(0)
        text = TextFieldState(contents, TextRange.Zero)
    }
}

internal class ProjectFilesState(private val api: FilesApi) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val requests = mutableStateMapOf<String, Job>()
    private val scrolls = mutableMapOf<String, LazyListState>()
    val listings = mutableStateMapOf<String, Load<Listing>>()
    private var status: Job? = null
    var marks by mutableStateOf(emptyMap<String, String>())
        private set
    var partial by mutableStateOf(false)
        private set
    val available get() = api.available
    var directory by mutableStateOf(ROOT)
        private set
    var file by mutableStateOf<OpenFile?>(null)
        private set

    fun start() {
        if (available && ROOT !in listings) refresh(ROOT)
    }

    fun refreshing(path: String) = path in requests

    fun scroll(path: String) = scrolls.getOrPut(path) { LazyListState() }

    fun enter(path: String) {
        directory = path
        if (listings[path] !is Load.Done) list(path)
    }

    fun up(): Boolean {
        if (directory == ROOT) return false
        enter(parentOf(directory))
        return true
    }

    fun refresh(path: String = directory) {
        list(path)
        if (!api.worktree) return
        status?.cancel()
        status = scope.launch {
            val result = withContext(Dispatchers.Default) {
                load { api.status() }.value?.let { it.marks() to it.truncated }
            }
            marks = result?.first.orEmpty()
            partial = result?.second == true
        }
    }

    private fun list(path: String) {
        requests[path]?.cancel()
        if (listings[path] !is Load.Done) listings[path] = Load.Loading
        val request = scope.launch(start = CoroutineStart.LAZY) {
            listings[path] = load { api.list(path) }
            if (requests[path] === currentCoroutineContext()[Job]) requests.remove(path)
        }
        requests[path] = request
        request.start()
    }

    fun open(entry: Entry) {
        val opened = OpenFile(entry)
        file = opened
        read(opened)
    }

    fun reload() {
        file?.takeUnless { it.saving }?.let(::read)
    }

    fun closeFile() {
        file?.reading?.cancel()
        file = null
    }

    fun save(closeAfter: Boolean = false) {
        val target = file ?: return
        if (target.saving || target.conflict || target.state != FileState.Ready) return
        val sent = target.text.text.toString()
        target.saving = true
        target.error = null
        scope.launch {
            try {
                when (val result = api.save(target.entry.path, sent, target.hash)) {
                    is Saved.Written -> {
                        target.base = sent
                        target.hash = result.hash
                        refresh(parentOf(target.entry.path))
                        if (closeAfter && file === target && !target.dirty) closeFile()
                    }
                    Saved.Stale -> target.conflict = true
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (error: Exception) {
                target.error = failure(error)
            } finally {
                target.saving = false
            }
        }
    }

    fun dismissError() {
        file?.error = null
    }

    fun dispose() = scope.cancel()

    private fun read(target: OpenFile) {
        target.reading?.cancel()
        target.state = FileState.Reading
        target.conflict = false
        target.error = null
        target.reading = scope.launch {
            target.state = try {
                when (val result = api.open(target.entry)) {
                    is Opened.Text -> {
                        target.hash = result.hash
                        target.base = result.contents
                        target.fill(result.contents)
                        FileState.Ready
                    }
                    Opened.Binary -> FileState.Refused(BINARY)
                    Opened.TooLarge -> FileState.Refused(TOO_LARGE)
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (error: Exception) {
                FileState.Refused(failure(error), retry = true)
            }
        }
    }
}

internal class FilesRetainer : ViewModel() {
    private val held = mutableMapOf<String, ProjectFilesState>()

    fun hold(key: String, create: () -> ProjectFilesState) = held.getOrPut(key, create)

    fun release(key: String) {
        held.remove(key)?.dispose()
    }

    override fun onCleared() {
        held.values.forEach(ProjectFilesState::dispose)
        held.clear()
    }

    companion object {
        val factory = viewModelFactory { initializer { FilesRetainer() } }
    }
}
