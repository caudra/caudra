package ai.caudra.android.computers

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.collectLatest

private const val WATCH_RETRY_MS = 3_000L

/** A turn as the app shows it: every event so far, and where the next look starts. `prompt` is null for a turn that
 * began elsewhere, as the hub's events leave it out. */
internal data class LiveTurn(
    val session: String, val prompt: String?, val status: TurnStatus = TurnStatus.Running, val events: List<TurnEvent> = emptyList(),
    val asks: List<Ask> = emptyList(), val next: Long = 0, val revision: Long = 0,
) {
    val running get() = status == TurnStatus.Running

    /** This turn with what `view` adds, null when `view` tells of a newer turn in the same session. */
    fun with(view: TurnView): LiveTurn? = if (view.revision < revision) null
    else copy(status = view.status, events = events + view.events, asks = view.asks, next = view.next, revision = view.revision)
}

/** The one turn the app follows in a computer. `began` and `ended` hear the turns that start and end here. */
internal class TurnFollower(
    private val watch: suspend (session: String, seen: Long, after: Long) -> TurnView,
    private val began: () -> Unit = {},
    private val ended: (session: String) -> Unit = {},
) {
    private val begun = MutableStateFlow(0)
    var turn by mutableStateOf<LiveTurn?>(null)
        private set
    /** The turns shown before it in the same session, oldest first. */
    var past by mutableStateOf(emptyList<LiveTurn>())
        private set
    /** Why the app lost sight of the turn, while it tries again. */
    var lost by mutableStateOf<Refusal?>(null)
        private set

    /** Shows the turn that `view` answers a prompt with. */
    fun follow(view: TurnView, prompt: String) {
        begin(LiveTurn(view.session, prompt))
        show(requireNotNull(turn?.with(view)))
    }

    /** Shows the turn that `session` runs already. */
    fun attach(session: String) = begin(LiveTurn(session, null))

    private fun begin(next: LiveTurn) {
        val before = turn
        past = if (before?.session == next.session) past + before else emptyList()
        turn = next
        lost = null
        began()
        begun.value++
    }

    private fun show(next: LiveTurn) {
        turn = next
        lost = null
        if (!next.running) ended(next.session)
    }

    /** Follows each turn until it ends or another begins. Cancelling it loses nothing: the next call goes on from what
     * is shown. */
    suspend fun run() = begun.collectLatest { look() }

    private suspend fun look() {
        while (true) {
            val seen = turn?.takeIf { it.running } ?: return
            val view = try {
                watch(seen.session, seen.revision, seen.next)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (error: Exception) {
                if (turn !== seen) return
                val refusal = refusalOf(error)
                if (refusal.notFound) {
                    show(seen.copy(status = TurnStatus.Interrupted, asks = emptyList()))
                    return
                }
                lost = refusal
                delay(WATCH_RETRY_MS)
                continue
            }
            if (turn !== seen) return
            val next = seen.with(view)
            if (next == null) return attach(seen.session)
            show(next)
        }
    }
}
