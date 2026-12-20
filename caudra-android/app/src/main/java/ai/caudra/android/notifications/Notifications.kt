package ai.caudra.android.notifications

import ai.caudra.android.ConfirmSetting
import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import ai.caudra.android.network.nodeId
import ai.caudra.push.LiveStore
import ai.caudra.push.SESSIONS_CHANNEL
import ai.caudra.push.promotionStatus
import android.Manifest
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.NotificationsActive
import androidx.compose.material.icons.rounded.NotificationsNone
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import androidx.core.app.NotificationManagerCompat
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle

internal sealed interface NotificationTarget {
    data class Chat(val node: String, val session: String) : NotificationTarget
    data class App(val name: String) : NotificationTarget
    data object Inbox : NotificationTarget
    data object Home : NotificationTarget
}

private val sessionPath = Regex("/n/(self|${nodeId.pattern})/s/([a-zA-Z0-9_-]{1,128})")
private val appPath = Regex("/app/([a-z][a-z0-9_]{0,31})")
private val scheme = Regex("^caudra(?:-dev|-debug)?:///?")

internal fun notificationTarget(path: String): NotificationTarget? {
    val route = path.replaceFirst(scheme, "/")
    if (route == "/") return NotificationTarget.Home
    if (route == "/inbox") return NotificationTarget.Inbox
    appPath.matchEntire(route)?.let { return NotificationTarget.App(it.groupValues[1]) }
    val match = sessionPath.matchEntire(route) ?: return null
    return NotificationTarget.Chat(match.groupValues[1], match.groupValues[2])
}

@Composable
internal fun FollowControl(push: PushManager, server: Server, session: Session) {
    val status by push.status.collectAsStateWithLifecycle()
    if (!status.registered || status.serverId != server.id) return
    val followed = (session.node to session.id) in status.follows
    IconButton({
        if (followed) push.unfollow(server, session.node, session.id) else push.follow(server, session.node, session.id)
    }, enabled = !status.loading) {
        if (followed) Icon(Icons.Rounded.NotificationsActive, "Unpin", tint = MaterialTheme.colorScheme.primary)
        else Icon(Icons.Rounded.NotificationsNone, "Follow")
    }
}

private fun Context.settings(promotion: Boolean = false, sessions: Boolean = false) {
    val pages = buildList {
        if (sessions && Build.VERSION.SDK_INT >= 26) add(Intent(Settings.ACTION_CHANNEL_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_CHANNEL_ID, SESSIONS_CHANNEL))
        if (promotion && Build.VERSION.SDK_INT >= 36) add(Intent(Settings.ACTION_APP_NOTIFICATION_PROMOTION_SETTINGS))
        if (Build.VERSION.SDK_INT >= 26) add(Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS))
        add(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", packageName, null)))
    }
    for (page in pages) try {
        startActivity(page.putExtra(Settings.EXTRA_APP_PACKAGE, packageName))
        return
    } catch (_: ActivityNotFoundException) {
        continue
    }
}

@Composable
internal fun NotificationSetup(push: PushManager, computer: String, settings: () -> Unit) {
    val status by push.status.collectAsStateWithLifecycle()
    if (!status.offer) return
    NotificationOffer(computer, status.channels, push::decline) { service ->
        if (service != null) push.enable(service.id) else push.decline()
        settings()
    }
}

@Composable
internal fun NotificationOffer(computer: String, channels: List<PushChannel>, decline: () -> Unit, select: (PushChannel?) -> Unit) {
    val service = defaultChannel(channels)
    val choosing = service == null && channels.isNotEmpty()
    val explanation = when {
        service != null -> "${service.name} will deliver encrypted alerts."
        choosing -> "Choose a service to deliver encrypted alerts to this phone."
        else -> "You’ll need to install a push service first."
    }
    AlertDialog(
        onDismissRequest = decline,
        icon = { Icon(Icons.Rounded.NotificationsActive, null) },
        title = { Text("Get session alerts?") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text(computer, style = MaterialTheme.typography.titleMedium)
                Text("Get notified when a session needs your input or finishes while you’re away. $explanation")
                if (choosing) channels.forEach { option ->
                    Button({ select(option) }, Modifier.fillMaxWidth()) { Text("Use ${option.name}") }
                }
                Text("To change this later, tap the computer name, then Settings and Notifications.")
            }
        },
        confirmButton = {
            if (!choosing) Button({ select(service) }) {
                Text(if (service == null) "Set up notifications" else "Turn on alerts")
            }
        },
        dismissButton = { TextButton(decline) { Text("Not now") } },
    )
}

@Composable
internal fun LiveProgressSettings() {
    val context = LocalContext.current
    val store = remember { LiveStore(context.applicationContext) }
    var follow by remember { mutableStateOf(store.followTurns) }
    var counts by remember { mutableStateOf(store.countsOnly) }
    var promotion by remember { mutableStateOf("") }
    LifecycleResumeEffect(Unit) {
        promotion = promotionStatus(context)
        onPauseOrDispose { }
    }
    HorizontalDivider()
    Text("Live progress", style = MaterialTheme.typography.titleMedium)
    Text("For computers with alerts on, use the bell in a chat to follow its progress in Android notifications.", style = MaterialTheme.typography.bodyMedium)
    Preference("Follow turns I start on this phone", follow) { follow = it; store.followTurns = it }
    Preference("Show counts instead of task text in new updates", counts) { counts = it; store.countsOnly = it }
    if (promotion == "blocked") TextButton({ context.settings(true) }) { Text("Allow live updates in Android settings") }
}

@Composable
internal fun Notifications(push: PushManager, computer: String) {
    val context = LocalContext.current
    val status by push.status.collectAsStateWithLifecycle()
    var allowed by remember { mutableStateOf(false) }
    var blocked by remember { mutableStateOf(false) }
    var disable by remember { mutableStateOf(false) }
    var change by remember { mutableStateOf<PushChannel?>(null) }
    var channel by remember { mutableStateOf<String?>(null) }
    var denied by remember { mutableStateOf(false) }
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        allowed = granted
        denied = !granted
        if (granted) channel?.let(push::enable)
        channel = null
    }
    LifecycleResumeEffect(Unit) {
        allowed = NotificationManagerCompat.from(context).areNotificationsEnabled()
        blocked = context.sessionsBlocked()
        onPauseOrDispose { }
    }
    fun enable(option: PushChannel) {
        when {
            allowed -> push.enable(option.id)
            Build.VERSION.SDK_INT >= 33 && !denied -> {
                channel = option.id
                permission.launch(Manifest.permission.POST_NOTIFICATIONS)
            }
            else -> context.settings()
        }
    }
    val service = status.channels.find { it.saved }
    if (status.loading) LinearProgressIndicator(Modifier.fillMaxWidth())
    if (allowed && blocked) {
        Text("Android is blocking alerts in the Sessions category.")
        OutlinedButton({ context.settings(sessions = true) }) { Text("Allow session alerts") }
    }
    if (!allowed && (denied || status.enabled)) Text("Android is blocking notifications. Allow them in system settings.")
    status.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
    status.message?.let { Text(it) }
    if (status.registered) {
        Text("Session alerts via ${service?.name ?: "the push service"}", style = MaterialTheme.typography.titleMedium)
        DeliverySettings()
    } else if (!status.loading) {
        if (status.channels.isEmpty()) {
            Text("No push service found. Install a UnifiedPush distributor such as ntfy, then check again.")
            OutlinedButton(push::sync) { Text("Check again") }
        } else {
            Text("Get alerts when a session needs you or finishes. The push service carries encrypted alerts for all computers on this phone.")
            status.channels.forEach { option ->
                Button({ if (service != null && !option.saved) change = option else enable(option) }) { Text("Use ${option.name}") }
            }
        }
    }
    if (status.enabled) TextButton({ disable = true }) { Text("Turn off for this computer") }
    HorizontalDivider()
    TextButton({ context.settings() }) { Text("Android notification settings") }
    if (status.registered && allowed && !blocked) {
        var testing by remember { mutableStateOf(false) }
        if (!testing) TextButton({ testing = true }) { Text("Missing alerts?") }
        else OutlinedButton(push::test, enabled = !status.loading) { Text("Send test notification") }
    }
    if (disable) ConfirmSetting("Turn off alerts for $computer?", "This also removes its live progress cards. Other computers won’t change.",
        "Turn off", { disable = false }, push::disable)
    change?.let { option ->
        ConfirmSetting("Switch to ${option.name}?", "This changes the push service for every computer on this phone. Alerts may pause while they reconnect.",
            "Switch", { change = null }) { enable(option) }
    }
}

@Composable
internal fun Preference(label: String, checked: Boolean, enabled: Boolean = true, change: (Boolean) -> Unit) {
    Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).toggleable(checked, enabled, role = Role.Switch, onValueChange = change), verticalAlignment = Alignment.CenterVertically) {
        Text(label, Modifier.weight(1f).padding(end = 16.dp))
        Switch(checked, null, enabled = enabled)
    }
}
