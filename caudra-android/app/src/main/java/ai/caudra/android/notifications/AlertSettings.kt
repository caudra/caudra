package ai.caudra.android.notifications

import ai.caudra.android.chat.pathSegment
import ai.caudra.android.network.ServerError
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import java.util.Calendar
import java.util.TimeZone
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch
import org.json.JSONObject

private const val PATH = "/api/devices/self/notifications"
private const val DAY_MINUTES = 1440
private const val MORNING = 8

internal enum class Completion(val wire: String, val label: String) {
    Sound("sound", "With sound"), Silent("silent", "Silently"), Digest("digest", "One summary after 15 minutes"),
}

internal data class Hours(val start: Int, val end: Int, val zone: String) {
    init {
        require(start in 0 until DAY_MINUTES && end in 0 until DAY_MINUTES && start != end && zone.isNotBlank())
    }
}

internal data class Policy(val quiet: Hours?, val completion: Completion) {
    fun body(): JSONObject {
        val hours = quiet?.let { JSONObject().put("start", it.start).put("end", it.end).put("time_zone", it.zone) }
        return JSONObject().put("quiet_hours", hours ?: JSONObject.NULL).put("completions", completion.wire)
    }
}

internal data class Silence(val muted: Boolean = false, val until: Long? = null) {
    fun active(now: Long) = muted || (until != null && until > now)
    fun body(): JSONObject = JSONObject().put("muted", muted).put("snoozed_until", until ?: JSONObject.NULL)
}

internal data class Alerts(val policy: Policy, val sessions: Map<Pair<String, String>, Silence>)

internal fun tomorrowMorning(now: Long, zone: TimeZone = TimeZone.getDefault()): Long = Calendar.getInstance(zone).run {
    timeInMillis = now
    add(Calendar.DATE, 1)
    set(Calendar.HOUR_OF_DAY, MORNING)
    set(Calendar.MINUTE, 0)
    set(Calendar.SECOND, 0)
    set(Calendar.MILLISECOND, 0)
    timeInMillis
}

private fun JSONObject.policy(): Policy {
    val quiet = when (val hours = get("quiet_hours")) {
        JSONObject.NULL -> null
        is JSONObject -> Hours(hours.getInt("start"), hours.getInt("end"), hours.getString("time_zone"))
        else -> error("Invalid quiet hours")
    }
    return Policy(quiet, Completion.entries.single { it.wire == getString("completions") })
}

private fun JSONObject.sessionKey() = getString("node") to getString("session")
private fun JSONObject.setting() = Silence(get("muted") as Boolean, when (val value = get("snoozed_until")) {
    JSONObject.NULL -> null
    is Number -> value.toLong()
    else -> error("Invalid snooze time")
})

private fun JSONObject.alerts(): Alerts {
    val rows = getJSONArray("sessions")
    return Alerts(policy(), buildMap {
        repeat(rows.length()) { index ->
            val row = rows.getJSONObject(index)
            require(put(row.sessionKey(), row.setting()) == null)
        }
    })
}

internal class AlertSettings(
    private val scope: CoroutineScope,
    private val request: suspend (String, String, JSONObject?) -> String,
) {
    var alerts by mutableStateOf<Alerts?>(null)
        private set
    var busy by mutableStateOf(false)
        private set
    var problem by mutableStateOf<String?>(null)
        private set

    private suspend fun write(policy: Policy): Policy {
        val saved = JSONObject(request("PUT", PATH, policy.body())).policy()
        require(saved == policy)
        return saved
    }

    fun refresh(zone: String = TimeZone.getDefault().id) = run {
        val current = JSONObject(request("GET", PATH, null)).alerts()
        val quiet = current.policy.quiet
        if (quiet == null || quiet.zone == zone) current
        else current.copy(policy = write(current.policy.copy(quiet = quiet.copy(zone = zone))))
    }

    fun save(policy: Policy) {
        val current = alerts ?: return
        run { current.copy(policy = write(policy)) }
    }

    fun change(key: Pair<String, String>, next: Silence, saved: () -> Unit) {
        val current = alerts ?: return
        require(listOf(key.first, key.second).none { it.isBlank() || it == "." || it == ".." })
        run {
            val path = "$PATH/${pathSegment(key.first)}/${pathSegment(key.second)}"
            val reply = JSONObject(request("PUT", path, next.body()))
            require(reply.sessionKey() == key && reply.setting() == next)
            saved()
            current.copy(sessions = if (next == Silence()) current.sessions - key else current.sessions + (key to next))
        }
    }

    private fun run(action: suspend () -> Alerts) {
        if (busy) return
        val writing = alerts != null
        busy = true
        problem = null
        scope.launch {
            try {
                alerts = action()
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                alerts = null
                problem = when {
                    failure is ServerError && failure.status == 404 -> "Notification settings aren’t available here."
                    writing -> "Couldn’t confirm the notification settings. Reload to check what was saved."
                    else -> "Couldn’t load notification settings."
                }
            } finally {
                busy = false
            }
        }
    }
}
