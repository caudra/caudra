package ai.caudra.android.computers

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.launch

/** Reads one thing whenever asked, one read at a time, and once more when asked during a read. `read` handles its own
 * failures. */
internal class Reader(private val scope: CoroutineScope, private val read: suspend () -> Unit) {
    private var job by mutableStateOf<Job?>(null)
    private var stale = false
    val reading get() = job != null

    fun ask() {
        stale = true
        if (job != null) return
        val next = scope.launch(start = CoroutineStart.LAZY) {
            while (stale) {
                stale = false
                read()
            }
            if (job === currentCoroutineContext()[Job]) job = null
        }
        job = next
        next.start()
    }

    fun stop() {
        job?.cancel()
        job = null
    }
}
