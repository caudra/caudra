package ai.caudra.android.chat

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import kotlinx.coroutines.delay
import org.json.JSONObject

internal const val REQUEST_WAIT = "request_wait"
internal const val RETRY = "retry"
private const val SHOW_AFTER_MS = 2_000L
private const val READ_MS = 200L
private const val SECOND_MS = 1_000L
private const val MINUTE_S = 60L

/** What a request without output waits for, on the clock of [monotonicMs]. */
internal sealed interface RequestWait {
    val model: String?

    data class Provider(val name: String, override val model: String, val accepted: Boolean, val sentAt: Long, val slowAfter: Long) : RequestWait {
        fun slow(now: Long) = now - sentAt >= slowAfter
    }

    data class Retry(val message: String, val at: Long) : RequestWait {
        override val model get() = null
    }
}

/** What the reader can do about a wait, and what to know before doing it. */
internal enum class WaitOffer(val label: String, val note: String) {
    SendAgain("Send again", "Sending again may lose the request's place in the provider's queue, and the provider may bill both."),
    RetryNow("Retry now", "The request failed. Caudra tries it again when the time runs out."),
}

/** Where the request stands, whole for the eye and without its running time for a screen reader. */
internal data class WaitWords(val stands: String, val time: String, val offer: WaitOffer? = null)

/** Null while the wait is too short to need words. */
internal fun RequestWait.words(now: Long): WaitWords? = when (this) {
    is RequestWait.Retry -> {
        val left = (at - now + SECOND_MS - 1) / SECOND_MS
        WaitWords(message, if (left > 0) "retrying in ${clock(left)}" else "retrying now", WaitOffer.RetryNow.takeIf { left > 0 })
    }
    is RequestWait.Provider -> (now - sentAt).takeIf { it >= SHOW_AFTER_MS }?.let {
        val stands = if (slow(now)) "$name is slow to respond" else if (accepted) "$name accepted the request" else "Waiting for $name"
        WaitWords(stands, clock(it / SECOND_MS), WaitOffer.SendAgain.takeIf { slow(now) })
    }
}

private fun clock(seconds: Long) = if (seconds < MINUTE_S) "${seconds}s" else "${seconds / MINUTE_S}m ${seconds % MINUTE_S}s"

/** What the request waits for once [event] was heard at [now], null once output came or it ended. */
internal fun requestWait(event: JSONObject, now: Long): RequestWait? {
    if (event.text("type") == RETRY) {
        return RequestWait.Retry(event.text("message") ?: return null, now + event.optLong("delay_ms"))
    }
    val wait = event.optJSONObject("wait") ?: return null
    return RequestWait.Provider(
        wait.text("provider") ?: return null, wait.text("model").orEmpty(), wait.optBoolean("accepted"),
        now - wait.optLong("elapsed_ms"), wait.optLong("slow_after_ms", Long.MAX_VALUE),
    )
}

/** What to say of [wait] now, read again as it goes on. */
@Composable
internal fun waitWords(wait: RequestWait?): WaitWords? {
    var now by remember(wait) { mutableLongStateOf(monotonicMs()) }
    LaunchedEffect(wait) {
        while (wait != null) {
            delay(READ_MS)
            now = monotonicMs()
        }
    }
    return wait?.words(now)
}
