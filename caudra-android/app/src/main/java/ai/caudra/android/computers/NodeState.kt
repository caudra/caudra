package ai.caudra.android.computers

import ai.caudra.android.review.Tone
import java.util.Locale
import kotlin.math.roundToLong

private const val KIB = 1024.0
private const val WHOLE = ".0"
private const val WAITING = "waiting…"
private const val FEW_SECONDS = 5
private const val MINUTE = 60
private const val HOUR = 3600
private const val HOUR_ROUNDING_MINUTES = 5
private val byteUnits = listOf("GB" to KIB * KIB * KIB, "MB" to KIB * KIB, "kB" to KIB)
private const val UNKNOWN_STATE = "This app doesn't know this state. Update Caudra on this phone."

internal enum class PillTone { Muted, Ok, Warn, Busy }

internal val RunState.tone get() = when (this) {
    RunState.Running -> PillTone.Ok
    RunState.Creating, RunState.Starting -> PillTone.Busy
    RunState.Crashed, RunState.Missing, RunState.Unknown -> PillTone.Warn
    RunState.Paused, RunState.Stopped -> PillTone.Muted
}

internal data class NodeText(val label: String, val tone: PillTone, val detail: String? = null)

/** How Caudra in a computer stands and what it means for the person. `unreached` when its machine does not let this hub
 * reach it. */
internal fun nodeStateText(phase: NodePhase, up: Boolean, disposable: Boolean = false, unreached: Boolean = false): NodeText = when (phase) {
    NodePhase.Disabled -> NodeText("Off", PillTone.Muted)
    NodePhase.Connected -> NodeText("Connected", PillTone.Ok)
    NodePhase.Expired -> NodeText("Expired", PillTone.Warn, "This computer's time is over, so Caudra no longer runs in it.")
    NodePhase.Unconfirmed ->
        NodeText("Not confirmed", PillTone.Warn, "This hub has not confirmed the computer. Turn Caudra off and on again if this stays.")
    NodePhase.Registered, NodePhase.Disconnected -> when {
        !up -> NodeText("Computer stopped", PillTone.Muted, "Start the computer to start or continue a session.")
        unreached -> NodeText("Not connected", PillTone.Warn)
        disposable -> NodeText("Not connected", PillTone.Warn, "Caudra is starting in the computer.")
        else -> NodeText("Not connected", PillTone.Warn, "Caudra is starting in the computer. If this stays, restart the computer.")
    }
    NodePhase.Unknown -> NodeText("Unknown", PillTone.Warn, UNKNOWN_STATE)
}

/** The build to install, null while the machine that holds the computer has none this hub can use. `hub` is null for
 * the hub's own computers. */
internal fun readyBuild(builds: NodeBuilds, hub: NodeBuilds?): Digest? =
    builds.archives.firstOrNull()?.takeIf { hub == null || hub.protocol == builds.protocol }

/** Whether the computer's chosen build differs from the newest one its machine has for this hub. */
internal fun nodeOutdated(status: NodeStatus, builds: NodeBuilds?): Boolean {
    val newest = builds?.archives?.firstOrNull()
    return status.archive != null && newest != null && status.archive != newest
}

private val refused = mapOf(
    "busy" to "Another turn is running in this session.",
    "workspace" to "Caudra can't use that folder. It must be inside the workspace, and no part of its path may be a symbolic link.",
    "exists" to "The computer already has a session with this ID.",
    "mismatch" to "The session in the computer doesn't match this one, so it can't continue.",
    "servers" to "The computer no longer offers an MCP server you picked, so your prompt did not run. Change MCP servers, or start again if the session is new.",
    "prompt" to "The computer didn't accept the prompt.",
    "cancelled" to "The turn was stopped before it started.",
    "unavailable" to "Caudra in the computer couldn't start the turn. Try again.",
)

private val failed = mapOf(
    "rejected" to "The model provider refused the request.",
    "context_overflow" to "The conversation no longer fits the model.",
    "model_unavailable" to "The model is not available.",
    "rate_limited" to "The model provider limits how often this account may ask. Try again later.",
    "unavailable" to "The model provider is not available. Try again later.",
    "unreachable" to "This hub couldn't reach the model provider.",
    "timeout" to "The model took too long to answer.",
    "refused" to "This hub couldn't complete the model request.",
)

private val refusalReasons = mapOf(
    "denied" to "This hub refused the model request. The limits for this turn or for today may be used up. You can raise them in Model access.",
    "billing" to "The account at the model provider has no credit or usage left.",
    "provider_auth" to "The model provider didn't accept the account's key.",
)

private const val TURN_REFUSED = "The computer refused the turn."
private const val TURN_FAILED = "The turn failed."

internal data class EndText(val text: String, val tone: Tone)

/** How a turn that no longer runs ended, null while it runs or when it simply finished. */
internal fun turnEndText(status: TurnStatus): EndText? = when (status) {
    TurnStatus.Running -> null
    is TurnStatus.Refused -> EndText(refused[status.reason] ?: TURN_REFUSED, Tone.Danger)
    TurnStatus.FundingChanged -> EndText("Model access changed, so the turn stopped.", Tone.Warning)
    TurnStatus.Interrupted -> EndText("The computer went away. What it saved shows here once it is back.", Tone.Warning)
    TurnStatus.Unknown -> EndText(UNKNOWN_STATE, Tone.Warning)
    is TurnStatus.Ended -> when (status.end) {
        TurnEnd.Finished -> null
        TurnEnd.MaxTokens -> EndText("The answer reached the model's output limit.", Tone.Warning)
        TurnEnd.MaxTurns -> EndText("The turn reached its limit of steps.", Tone.Warning)
        TurnEnd.Cancelled -> EndText("Stopped.", Tone.Info)
        TurnEnd.Refusal -> EndText("The model declined to answer.", Tone.Warning)
        TurnEnd.Failed -> EndText(
            refusalReasons[status.reason] ?: failed[status.failure] ?: status.message?.takeIf(String::isNotBlank) ?: TURN_FAILED, Tone.Danger,
        )
        TurnEnd.Unknown -> EndText(UNKNOWN_STATE, Tone.Warning)
    }
}

internal fun sizeText(bytes: Double): String {
    val (unit, size) = byteUnits.firstOrNull { bytes >= it.second } ?: return "${bytes.toLong()} bytes"
    return "${String.format(Locale.US, "%.1f", bytes / size).removeSuffix(WHOLE)} $unit"
}

/** `seconds` as a person says it: "less than 5 s", "about 40 s", "about 3 min", "about 1 h 10 min". */
internal fun timeLeftText(seconds: Double): String {
    if (seconds < FEW_SECONDS) return "less than $FEW_SECONDS s"
    val few = (seconds / FEW_SECONDS).roundToLong() * FEW_SECONDS
    if (few < MINUTE) return "about $few s"
    val whole = (seconds / MINUTE).roundToLong().coerceAtLeast(1)
    if (seconds < HOUR && whole < MINUTE) return "about $whole min"
    val minutes = (seconds / MINUTE / HOUR_ROUNDING_MINUTES).roundToLong() * HOUR_ROUNDING_MINUTES
    val rest = minutes % MINUTE
    return "about ${minutes / MINUTE} h" + if (rest == 0L) "" else " $rest min"
}

/** The share done, null while the total is not known. */
internal fun fraction(progress: Progress): Float? =
    progress.total?.takeIf { it > 0 }?.let { (progress.done.toFloat() / it).coerceAtMost(1f) }

internal fun progressText(progress: Progress): String {
    val stalled = progress.rate == 0.0
    val amount = when {
        progress.total != null -> "${sizeText(progress.done.toDouble())} of ${sizeText(progress.total.toDouble())}"
        progress.done > 0 -> sizeText(progress.done.toDouble())
        else -> null
    }
    val pace = if (stalled) WAITING else progress.rate?.let { "${sizeText(it)}/s" }
    val left = progress.secondsLeft?.takeUnless { stalled }?.let { "${timeLeftText(it)} left" }
    return listOfNotNull(amount, pace, left).joinToString(" · ")
}
