package ai.caudra.android.apps

import ai.caudra.android.network.ServerError
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Pause
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.WarningAmber
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.util.Locale
import kotlin.math.abs
import kotlin.math.ceil

private const val NOTHING_NEEDS_ATTENTION = "Nothing needs attention."
private const val NO_TRIGGERS = "This app has no triggers. Its tools run only when something calls them."
private const val NO_CONNECTIONS = "This app uses no connections."
private const val LOAD_FAILED = "Couldn’t load this app’s details."
private const val APP_GONE = "This app is no longer installed."
private const val TRIGGERS_CHANGED = "The triggers changed since you last looked. Check them and try again."
private const val CHANGE_UNCONFIRMED = "Couldn’t confirm the change. Check the trigger below before you try again."
private const val MCP_SERVICE = "mcp"
private const val SESSION_SERVICE = "session"
private const val ON_WEB = "in Caudra on the web"
private const val NOT_FOUND = 404
private const val SECOND_MS = 1000L
private const val MINUTE_MS = 60 * SECOND_MS
private const val HOUR_MS = 60 * MINUTE_MS
private const val DAY_MS = 24 * HOUR_MS
private const val KIB = 1024L
private const val MIB = KIB * KIB
private const val SHORT_DIGEST = 12
private const val EVERY = "*"
private const val CRON_FIELDS = 5
private val relativeUnits = listOf("day" to DAY_MS, "hour" to HOUR_MS, "minute" to MINUTE_MS)
private val weekdays = listOf("Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday")
private val step = Regex("\\*/(\\d+)")
private val number = Regex("\\d+")
private val weekdayNames = weekdays.associateBy { it.take(3).lowercase() }
private val triggerName = Regex("[a-z][a-z0-9_]{0,31}")
private val errorKinds = mapOf(
    "script" to "the tool threw an error",
    "output" to "its result did not match what the tool declares",
    "capability" to "it reached for something the app does not declare",
    "read_only" to "a read-only tool tried to write",
    "limit" to "it hit a limit",
    "cancelled" to "it was cancelled",
    "unknown_outcome" to "a write may or may not have reached the service",
    "internal" to "Caudra could not run it",
)

internal enum class Occurrence(val label: String, val attention: Boolean) {
    Waiting("Waiting", false), Starting("Starting", false), Running("Running", false),
    Completed("Completed", false), Failed("Failed", true), Refused("Refused", true),
    Skipped("Skipped", false), Limited("Limited", true), Unknown("Unknown", true),
}

internal enum class BindingStatus(val label: String, val attention: Boolean) {
    Connected("Connected", false), Missing("Removed", true), OtherUser("Signed in as someone else", true),
    Outdated("Bound for another revision", true), Disabled("Server disabled", true),
    Changed("Server changed since granted", true), Unknown("Unknown", true),
}

internal data class LastFired(val at: Long, val status: Occurrence)

internal data class Trigger(
    val name: String,
    val schedule: String?,
    val next: Long?,
    val pausedAt: Long?,
    val last: LastFired?,
) {
    val paused get() = pausedAt != null
}

internal data class Binding(val role: String, val status: BindingStatus, val grantedAt: Long, val evidence: String)

internal data class Reason(val title: String, val advice: String)

internal data class Running(val tool: String, val startedAt: Long)

internal data class AppDetail(
    val revision: String,
    val description: String,
    val activatedAt: Long,
    val health: Health,
    val reasons: List<Reason>,
    val running: Running?,
    val triggers: List<Trigger>,
    val bindings: List<Binding>,
    val revisions: Int,
    val stateBytes: Long,
    val stateLimit: Long,
)

private fun JSONObject.text(key: String) = get(key) as String
private fun JSONObject.shown(key: String) = visibleText(text(key))
private fun JSONObject.millis(key: String) = (get(key) as Number).toLong()
private fun JSONObject.optMillis(key: String) = if (isNull(key)) null else millis(key)
private fun JSONObject.optText(key: String) = if (isNull(key)) null else shown(key)
private fun <T> JSONObject.rows(key: String, read: (JSONObject) -> T): List<T> =
    getJSONArray(key).let { rows -> List(rows.length()) { read(rows.getJSONObject(it)) } }

internal fun health(value: String) = when (value) {
    "failing" -> Health.Failing
    "needs_setup" -> Health.NeedsSetup
    "limited" -> Health.Limited
    "paused" -> Health.Paused
    "ok" -> Health.Ok
    else -> Health.Unknown
}

private fun occurrence(value: String) = when (value) {
    "pending" -> Occurrence.Waiting
    "leased" -> Occurrence.Starting
    "started" -> Occurrence.Running
    "completed" -> Occurrence.Completed
    "failed" -> Occurrence.Failed
    "refused" -> Occurrence.Refused
    "skipped" -> Occurrence.Skipped
    "limited" -> Occurrence.Limited
    else -> Occurrence.Unknown
}

private fun bindingStatus(value: String) = when (value) {
    "connected" -> BindingStatus.Connected
    "missing" -> BindingStatus.Missing
    "other_user" -> BindingStatus.OtherUser
    "outdated" -> BindingStatus.Outdated
    "disabled" -> BindingStatus.Disabled
    "changed" -> BindingStatus.Changed
    else -> BindingStatus.Unknown
}

internal fun relativeTime(at: Long, now: Long): String {
    val elapsed = at - now
    val (unit, size) = relativeUnits.firstOrNull { abs(elapsed) >= it.second } ?: ("second" to SECOND_MS)
    val count = abs(elapsed) / size
    if (count == 0L) return "now"
    if (unit == "day" && count == 1L) return if (elapsed < 0) "yesterday" else "tomorrow"
    val duration = String.format(Locale.US, "%,d %s%s", count, unit, if (count == 1L) "" else "s")
    return if (elapsed < 0) "$duration ago" else "in $duration"
}

internal fun byteSize(bytes: Long): String = when {
    bytes < KIB -> "$bytes bytes"
    bytes < MIB -> String.format(Locale.US, "%,d KiB", ceil(bytes.toDouble() / KIB).toLong())
    else -> String.format(Locale.US, "%.1f MiB", bytes.toDouble() / MIB)
}

private fun days(field: String): String? {
    if (field == "1-5" || field.equals("mon-fri", ignoreCase = true)) return "Weekdays"
    val names = field.split(',').map { day ->
        weekdayNames[day.lowercase()] ?: day.toIntOrNull()?.takeIf { it in 0..7 }?.let { weekdays[it % weekdays.size] } ?: return null
    }.distinct()
    return if (names.size == 1) "Every ${names.single()}" else "${names.dropLast(1).joinToString()} and ${names.last()}"
}

internal fun scheduleText(cron: String, timezone: String?): String {
    val fields = cron.trim().split(Regex("\\s+"))
    val zone = timezone?.takeIf { it.isNotEmpty() }?.let { ", $it" }.orEmpty()
    val fallback = "Cron $cron$zone"
    if (fields.size != CRON_FIELDS) return fallback
    val (minute, hour, day, month, weekday) = fields
    val daily = day == EVERY && month == EVERY
    val minuteStep = step.matchEntire(minute)?.groupValues?.get(1)
    val hourStep = step.matchEntire(hour)?.groupValues?.get(1)
    val exactMinute = number.matches(minute)
    if (daily && weekday == EVERY && hour == EVERY) {
        if (minute == EVERY) return "Every minute$zone"
        if (minuteStep != null) return "Every $minuteStep minutes$zone"
        if (exactMinute) return "Every hour at :${minute.padStart(2, '0')}$zone"
    }
    if (exactMinute && daily && weekday == EVERY && hourStep != null) return "Every $hourStep hours at :${minute.padStart(2, '0')}$zone"
    if (exactMinute && number.matches(hour)) {
        val at = "${hour.padStart(2, '0')}:${minute.padStart(2, '0')}"
        if (daily && weekday == EVERY) return "Every day at $at$zone"
        if (daily) days(weekday)?.let { return "$it at $at$zone" }
        if (number.matches(day) && month == EVERY && weekday == EVERY) return "Day $day of every month at $at$zone"
    }
    return fallback
}

private fun bindAdvice(role: String) = "ask the agent to bind $role with apps.bind."

private fun reason(row: JSONObject, now: Long): Reason = with(row) {
    val outcome = { if (text("status") == "refused") "was refused" else "failed" }
    when (text("kind")) {
        "run_failed" -> Reason(
            "${shown("tool")} ${outcome()}${optText("error")?.let { ": ${errorKinds[it] ?: it}" }.orEmpty()}",
            "Open Recent runs to check when this happened. Ask the agent to investigate.",
        )
        "trigger_failed" -> Reason(
            "Trigger ${shown("trigger")} ${outcome()}${optText("detail")?.let { ": $it" }.orEmpty()}",
            "Check the trigger’s history $ON_WEB.",
        )
        "outcome_unknown" -> Reason(
            "${shown("tool")} may or may not have taken effect",
            "Check the service before trying again. It may have received the change.",
        )
        "run_stalled" -> Reason(
            "${shown("tool")} started ${relativeTime(millis("started_at"), now)} and never finished",
            "Check whether the service received the change before dismissing this run $ON_WEB.",
        )
        "unbound" -> {
            val role = shown("role")
            when (val service = shown("service")) {
                SESSION_SERVICE -> Reason("$role has no session to send messages to", "Ask the agent to bind $role with apps.bind.")
                MCP_SERVICE -> Reason("Role $role has no MCP server", "Ask the agent to publish the app again or to bind $role with apps.bind.")
                else -> Reason("Role $role has no $service connection", "Connect $service under Integrations $ON_WEB, then ${bindAdvice(role)}")
            }
        }
        "connection_gone" -> Reason(
            "Role ${shown("role")} uses ${shown("label").ifEmpty { shown("connection") }}, which was removed",
            "Connect ${shown("service")} again under Integrations $ON_WEB, then ${bindAdvice(shown("role"))}",
        )
        "trigger_limited" -> Reason(
            "Trigger ${shown("trigger")} used up its runs for the hour",
            "Caudra records further occurrences as limited without running them until the hour passes.",
        )
        "trigger_paused" -> Reason("${shown("trigger")} is paused", "Turn it back on under Triggers.")
        "mcp_server_gone" -> {
            val cause = when (text("cause")) {
                "removed" -> "was removed"
                "disabled" -> "is disabled"
                else -> "changed since the role was granted it"
            }
            Reason(
                "Role ${shown("role")} uses MCP server ${shown("server")}, which $cause",
                "Fix ${shown("server")} under MCP $ON_WEB, then ${bindAdvice(shown("role"))}",
            )
        }
        "mcp_unusable" -> {
            val (problem, advice) = when (text("cause")) {
                "sign_in" -> "it needs you to sign in" to "Sign in to the server under MCP $ON_WEB."
                "refused" -> "it refuses the account you signed in with" to "Sign in with another account under MCP $ON_WEB."
                "start_failed" -> "it did not start" to "Check the server’s status under MCP $ON_WEB."
                "tool_gone" -> "a tool the role was granted is gone" to "Ask the agent to publish the app again or to bind the role with apps.bind."
                "grant_changed" -> "a tool granted as read-only may now write" to "Ask the agent to bind the role again so you can approve the tool as one that writes."
                else -> "your MCP config did not load" to "Fix the error in mcp.toml. Until then Caudra cannot tell whether the server changed."
            }
            Reason("Role ${shown("role")} cannot use MCP server ${shown("server")}: $problem", advice)
        }
        "decisions_unavailable" -> {
            val (problem, advice) = when (text("cause")) {
                "not_configured" -> "none is configured" to "Set up a decision engine under Models $ON_WEB."
                "credential" -> "its key is missing" to "Save the decision engine’s key under Models $ON_WEB."
                else -> "it refused its key" to "Replace the decision engine’s key under Models $ON_WEB."
            }
            Reason("The app cannot ask the decision engine: $problem", advice)
        }
        "embeddings_unavailable" -> {
            val (problem, advice) = when (text("cause")) {
                "not_configured" -> "none is configured" to "Set up an embedding endpoint under Models $ON_WEB."
                "credential" -> "its key is missing" to "Save the embedding endpoint’s key under Models $ON_WEB."
                else -> "it refused its key" to "Replace the embedding endpoint’s key under Models $ON_WEB."
            }
            Reason("The app cannot ask the embedding endpoint: $problem", advice)
        }
        else -> Reason("Something needs attention", "Update Caudra on this device to see the details.")
    }
}

private fun trigger(row: JSONObject) = with(row) {
    require(has("paused_at"))
    Trigger(
        text("name").also { require(triggerName.matches(it)) },
        when (text("kind")) {
            "schedule" -> visibleText(scheduleText(text("cron"), optText("timezone")))
            "webhook" -> null
            else -> throw IllegalArgumentException()
        },
        optMillis("next"),
        optMillis("paused_at"),
        optJSONObject("last")?.let { LastFired(it.millis("scheduled_for"), occurrence(it.text("status"))) },
    )
}

private fun binding(row: JSONObject) = with(row) {
    if (text("label").isBlank()) put("label", text("connection"))
    Binding(shown("role"), bindingStatus(text("status")), millis("granted_at"), visibleText(connectionEvidence(this)))
}

internal fun parseDetail(json: String, app: AppSummary, now: Long): AppDetail {
    val detail = JSONObject(json)
    require(detail.text("name") == app.name)
    if (detail.text("revision") != app.revision) throw RevisionChanged()
    val triggers = detail.rows("triggers", ::trigger)
    require(triggers.distinctBy { it.name }.size == triggers.size)
    val state = detail.getJSONObject("state")
    return AppDetail(
        app.revision,
        detail.shown("description"),
        detail.millis("activated_at"),
        health(detail.text("health")),
        detail.rows("reasons") { reason(it, now) },
        detail.optJSONObject("running")?.let { Running(it.shown("tool"), it.millis("started_at")) },
        triggers,
        detail.rows("bindings", ::binding),
        detail.getJSONArray("revisions").length(),
        state.millis("bytes"),
        state.millis("limit"),
    )
}

internal fun pausePath(app: AppSummary, shown: AppDetail, fresh: AppDetail, paused: Boolean, trigger: String?): String? {
    if (fresh.triggers.map { it.name to it.paused } != shown.triggers.map { it.name to it.paused }) return null
    require(trigger == null || fresh.triggers.any { it.name == trigger })
    require(fresh.triggers.filter { trigger == null || it.name == trigger }.any { it.paused != paused })
    val at = trigger?.let { "${app.path}/triggers/$it" } ?: "${app.path}/triggers"
    return "$at/${if (paused) "pause" else "resume"}"
}

private suspend fun AppsApi.detail(app: AppSummary, origin: String? = null) =
    parseDetail(client.request(server, "GET", app.path, expectedOrigin = origin), app, System.currentTimeMillis())

private suspend fun AppsApi.setPaused(app: AppSummary, shown: AppDetail, paused: Boolean, trigger: String?): Boolean {
    val origin = client.origin(server)
    val path = pausePath(app, shown, detail(app, origin), paused, trigger) ?: return false
    val answer = JSONObject(client.request(server, "POST", path, expectedOrigin = origin))
    require(answer.get(if (paused) "paused" else "resumed") is Number)
    return true
}

@Composable
internal fun AppDetails(api: AppsApi, app: AppSummary, refresh: Int) {
    val scope = rememberCoroutineScope()
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    var detail by remember { mutableStateOf<AppDetail?>(null) }
    var failure by remember { mutableStateOf<String?>(null) }
    var notice by remember { mutableStateOf<String?>(null) }
    var stale by remember { mutableStateOf(false) }
    var busy by remember { mutableStateOf(false) }
    var loading by remember { mutableStateOf(true) }
    var reload by remember { mutableIntStateOf(0) }

    LaunchedEffect(api, app, refresh, reload) {
        if (stale) return@LaunchedEffect
        loading = true
        try {
            detail = api.detail(app)
            failure = null
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: RevisionChanged) {
            stale = true
            detail = null
        } catch (error: ServerError) {
            failure = if (error.status == NOT_FOUND) APP_GONE else LOAD_FAILED
            if (error.status == NOT_FOUND) detail = null
        } catch (_: Exception) {
            failure = LOAD_FAILED
        } finally {
            loading = false
        }
    }

    fun retry() {
        reload++
    }

    fun change(paused: Boolean, trigger: String?) {
        val shown = detail ?: return
        if (loading || busy || stale || failure != null || lifecycle.currentState != Lifecycle.State.RESUMED) return
        busy = true
        notice = null
        scope.launch {
            try {
                if (!api.setPaused(app, shown, paused, trigger)) notice = TRIGGERS_CHANGED
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: RevisionChanged) {
                stale = true
                detail = null
            } catch (_: Exception) {
                notice = CHANGE_UNCONFIRMED
            } finally {
                busy = false
                reload++
            }
        }
    }

    val current = detail
    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(20.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        if (loading || busy) item { LinearProgressIndicator(Modifier.fillMaxWidth()) }
        if (stale) item { ErrorText(APP_CHANGED) }
        failure?.let { message -> item { AppNotice(message, retry = if (current == null) ::retry else null) } }
        notice?.let { message -> item { ErrorText(message) } }
        if (current != null) details(current, System.currentTimeMillis(), enabled = !busy && !loading && !stale && failure == null, change = ::change)
    }
}

private fun LazyListScope.details(detail: AppDetail, now: Long, enabled: Boolean, change: (Boolean, String?) -> Unit) {
    item { HealthBadge(detail.health) }
    if (detail.description.isNotBlank()) item { Text(detail.description) }

    item { Heading("Health") }
    if (detail.reasons.isEmpty()) item { Muted(NOTHING_NEEDS_ATTENTION) }
    items(detail.reasons) { reason ->
        Card {
            Text(reason.title, style = MaterialTheme.typography.titleSmall)
            Muted(reason.advice)
        }
    }
    detail.running?.let { running ->
        item { Muted("Running ${running.tool}, started ${relativeTime(running.startedAt, now)}") }
    }

    item { Heading("Triggers") }
    if (detail.triggers.isEmpty()) item { Muted(NO_TRIGGERS) }
    items(detail.triggers, key = { it.name }) { trigger -> TriggerCard(trigger, now, enabled, change) }
    if (detail.triggers.isNotEmpty()) item {
        val running = detail.triggers.any { !it.paused }
        OutlinedButton(onClick = { change(running, null) }, enabled = enabled) {
            Icon(if (running) Icons.Rounded.Pause else Icons.Rounded.PlayArrow, null, Modifier.size(18.dp))
            Text(if (running) "Pause all" else "Resume all", Modifier.padding(start = 8.dp))
        }
    }

    item { Heading("Connections") }
    if (detail.bindings.isEmpty()) item { Muted(NO_CONNECTIONS) }
    items(detail.bindings) { binding ->
        Card {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(binding.role, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.titleSmall)
                Pill(binding.status.label, binding.status.attention)
            }
            Muted(binding.evidence)
            Muted("Granted ${relativeTime(binding.grantedAt, now)}")
        }
    }

    item { Heading("About") }
    item {
        Card {
            Fact("Revision", detail.revision.take(SHORT_DIGEST))
            Fact("Active since", relativeTime(detail.activatedAt, now))
            Fact("Revisions", detail.revisions.toString())
            Fact("State", "${byteSize(detail.stateBytes)} of ${byteSize(detail.stateLimit)}")
        }
    }
}

@Composable
private fun TriggerCard(trigger: Trigger, now: Long, enabled: Boolean, change: (Boolean, String?) -> Unit) {
    Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.surfaceContainer) {
        Row(
            Modifier.toggleable(
                value = !trigger.paused,
                enabled = enabled,
                role = Role.Switch,
                onValueChange = { on -> change(!on, trigger.name) },
            ).padding(16.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(trigger.name, style = MaterialTheme.typography.titleSmall)
                Muted(trigger.schedule ?: "Webhook")
                val pausedAt = trigger.pausedAt
                val next = trigger.next
                when {
                    pausedAt != null -> Muted("Paused ${relativeTime(pausedAt, now)}")
                    next != null -> Muted("Next ${relativeTime(next, now)}")
                }
                trigger.last?.let { last ->
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                        Muted("Last fired ${relativeTime(last.at, now)}")
                        Pill(last.status.label, last.status.attention)
                    }
                }
            }
            Switch(checked = !trigger.paused, onCheckedChange = null, enabled = enabled)
        }
    }
}

@Composable
internal fun HealthBadge(health: Health) {
    val colors = MaterialTheme.colorScheme
    Surface(
        color = if (health.attention) colors.tertiaryContainer else colors.surfaceContainerHigh,
        contentColor = if (health.attention) colors.onTertiaryContainer else colors.onSurfaceVariant,
        shape = RoundedCornerShape(12.dp),
    ) {
        Row(Modifier.padding(horizontal = 12.dp, vertical = 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (health.attention) Icon(Icons.Rounded.WarningAmber, null, Modifier.size(18.dp))
            Text(health.label, style = MaterialTheme.typography.labelLarge)
        }
    }
}

@Composable
private fun Pill(label: String, attention: Boolean) {
    val colors = MaterialTheme.colorScheme
    Surface(
        color = if (attention) colors.errorContainer else colors.secondaryContainer,
        contentColor = if (attention) colors.onErrorContainer else colors.onSecondaryContainer,
        shape = RoundedCornerShape(8.dp),
    ) { Text(label, Modifier.padding(horizontal = 8.dp, vertical = 2.dp), style = MaterialTheme.typography.labelMedium) }
}

@Composable
private fun Card(content: @Composable () -> Unit) {
    Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.surfaceContainer) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) { content() }
    }
}

@Composable
private fun Heading(title: String) {
    Text(title, Modifier.padding(top = 8.dp), style = MaterialTheme.typography.titleMedium)
}

@Composable
private fun Muted(text: String) {
    Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
private fun ErrorText(text: String) {
    Text(text, color = MaterialTheme.colorScheme.error)
}

@Composable
private fun Fact(label: String, value: String) {
    Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Text(label, Modifier.weight(1f), color = MaterialTheme.colorScheme.onSurfaceVariant)
        Text(value)
    }
}
