package ai.caudra.android.notifications

import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.Session
import android.app.TimePickerDialog
import android.text.format.DateFormat
import android.text.format.DateUtils
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.NotificationsOff
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import java.util.Calendar
import java.util.TimeZone
import kotlinx.coroutines.delay

private const val START = 22 * 60
private const val END = 7 * 60
private val LocalSettings = staticCompositionLocalOf<AlertSettings?> { null }

@Composable
internal fun WithAlertSettings(client: ServerClient, server: Server, content: @Composable () -> Unit) {
    val scope = rememberCoroutineScope()
    val settings = remember(server) { AlertSettings(scope) { method, path, body -> client.request(server, method, path, body) } }
    LifecycleResumeEffect(settings) {
        settings.refresh()
        onPauseOrDispose { }
    }
    CompositionLocalProvider(LocalSettings provides settings, content = content)
}

@Composable
private fun currentSilence(session: Session): Silence {
    val setting = LocalSettings.current?.alerts?.sessions?.get(session.node to session.id) ?: return Silence()
    var now by remember(setting) { mutableLongStateOf(System.currentTimeMillis()) }
    val until = setting.until
    if (!setting.muted && until != null && until > now) LaunchedEffect(until, now) {
        delay((until - System.currentTimeMillis()).coerceAtLeast(1))
        now = System.currentTimeMillis()
    }
    return if (setting.active(now)) setting else Silence()
}

@Composable
internal fun SilenceIcon(session: Session) {
    val current = currentSilence(session)
    if (current != Silence()) Icon(Icons.Rounded.NotificationsOff, if (current.muted) "Notifications muted" else "Notifications snoozed", Modifier.padding(horizontal = 4.dp))
}

@Composable
private fun Settings(content: @Composable (AlertSettings, Alerts) -> Unit) {
    val settings = LocalSettings.current ?: return
    if (settings.busy) LinearProgressIndicator(Modifier.fillMaxWidth())
    settings.problem?.let {
        Text(it, color = MaterialTheme.colorScheme.error)
        TextButton({ settings.refresh() }) { Text("Reload settings") }
    }
    settings.alerts?.let { content(settings, it) }
}

@Composable
internal fun DeliverySettings() {
    Settings { settings, alerts ->
        val policy = alerts.policy
        var enabled by remember(policy) { mutableStateOf(policy.quiet != null) }
        var start by remember(policy) { mutableIntStateOf(policy.quiet?.start ?: START) }
        var end by remember(policy) { mutableIntStateOf(policy.quiet?.end ?: END) }
        var completion by remember(policy) { mutableStateOf(policy.completion) }
        val zone = TimeZone.getDefault().id
        Preference("Quiet hours", enabled, !settings.busy) { enabled = it }
        Text("Requests for your input still come through. Finished turns and errors wait for a summary when quiet hours end.", style = MaterialTheme.typography.bodyMedium)
        if (enabled) {
            Clock("From", start, !settings.busy) { start = it }
            Clock("Until", end, !settings.busy) { end = it }
            Text("Phone time zone: $zone", style = MaterialTheme.typography.bodyMedium)
            if (start == end) Text("Choose two different times.", color = MaterialTheme.colorScheme.error)
        }
        Text("Finished turns", style = MaterialTheme.typography.titleMedium)
        Column(Modifier.selectableGroup()) {
            Completion.entries.forEach { option ->
                Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).selectable(completion == option, !settings.busy, Role.RadioButton) { completion = option },
                    verticalAlignment = Alignment.CenterVertically) {
                    RadioButton(completion == option, null, enabled = !settings.busy)
                    Text(option.label, Modifier.padding(start = 12.dp))
                }
            }
        }
        val next = Policy(if (enabled && start != end) Hours(start, end, zone) else null, completion)
        val changed = next != policy && (!enabled || start != end)
        Button({ settings.save(next) }, enabled = changed && !settings.busy) { Text("Save notification settings") }
    }
}

@Composable
private fun Clock(label: String, minutes: Int, enabled: Boolean, change: (Int) -> Unit) {
    val context = LocalContext.current
    var open by remember { mutableStateOf(false) }
    val clock = Calendar.getInstance().apply { set(Calendar.HOUR_OF_DAY, minutes / 60); set(Calendar.MINUTE, minutes % 60) }
    TextButton({ open = true }, enabled = enabled) { Text("$label ${DateFormat.getTimeFormat(context).format(clock.time)}") }
    if (open) DisposableEffect(context) {
        val dialog = TimePickerDialog(context, { _, hour, minute -> change(hour * 60 + minute) }, minutes / 60, minutes % 60, DateFormat.is24HourFormat(context))
        dialog.setOnDismissListener { open = false }
        dialog.show()
        onDispose { dialog.dismiss() }
    }
}

@Composable
internal fun SessionAlerts(session: Session, back: () -> Unit) {
    Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(20.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            IconButton(back) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
            Text("Notifications", style = MaterialTheme.typography.titleLarge)
        }
        Text(session.title, style = MaterialTheme.typography.titleMedium)
        Text("Muting or snoozing stops all alerts for this chat on this phone, including requests for permission. You’ll still see them under Needs you.")
        Settings { settings, _ ->
            val key = session.node to session.id
            val current = currentSilence(session)
            var undo by remember(key) { mutableStateOf<Silence?>(null) }
            fun update(next: Silence, restore: Boolean = false) {
                settings.change(key, next) { undo = if (restore) null else current }
            }
            if (current.muted) Text("Notifications muted")
            else current.until?.let { Text("Snoozed until ${DateUtils.formatDateTime(LocalContext.current, it, DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_SHOW_TIME)}") }
            if (current != Silence()) TextButton({ update(Silence()) }, enabled = !settings.busy) { Text("Turn notifications back on") }
            else {
                TextButton({ update(Silence(until = System.currentTimeMillis() + DateUtils.HOUR_IN_MILLIS)) }, enabled = !settings.busy) { Text("Snooze for 1 hour") }
                TextButton({ update(Silence(until = tomorrowMorning(System.currentTimeMillis()))) }, enabled = !settings.busy) { Text("Snooze until tomorrow at 08:00") }
                TextButton({ update(Silence(muted = true)) }, enabled = !settings.busy) { Text("Mute") }
            }
            undo?.let { previous ->
                TextButton({ update(previous.takeIf { it.active(System.currentTimeMillis()) } ?: Silence(), true) }, enabled = !settings.busy) { Text("Undo") }
            }
        }
    }
}
