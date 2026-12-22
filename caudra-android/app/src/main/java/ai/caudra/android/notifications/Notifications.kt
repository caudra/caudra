package ai.caudra.android.notifications

import ai.caudra.android.ConfirmSetting
import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import ai.caudra.android.network.nodeId
import ai.caudra.push.AlertChannel
import ai.caudra.push.CategoryGroup
import ai.caudra.push.LiveStore
import ai.caudra.push.promotionStatus
import android.Manifest
import android.app.NotificationManager
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.OpenInNew
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.NotificationsActive
import androidx.compose.material.icons.rounded.NotificationsNone
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.dp
import androidx.core.app.NotificationManagerCompat
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.delay

private const val FOLLOW_CHECK_MS = 2 * 60_000L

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

internal class FollowAction(val label: String, val following: Boolean, val enabled: Boolean, val click: () -> Unit)

internal class SessionFollows(
    private val server: Server,
    private val status: PushStatus,
    private val setup: () -> Unit,
    private val change: (String, String, Boolean) -> Unit,
) {
    fun action(session: Session): FollowAction? {
        if (status.serverId != server.id) return null
        val node = session.host ?: session.node
        val following = (node to session.id) in status.follows
        if (!status.registered && !following) return FollowAction("Set up notifications to follow", false, !status.loading, setup)
        return FollowAction(if (following) "Unfollow live progress" else "Follow live progress", following, !status.loading) {
            change(node, session.id, !following)
        }
    }
}

internal val LocalSessionFollows = compositionLocalOf<SessionFollows?> { null }

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun WithSessionFollows(push: PushManager, server: Server, content: @Composable () -> Unit) {
    val status by push.status.collectAsStateWithLifecycle()
    val context = LocalContext.current.applicationContext
    var setup by remember(server) { mutableStateOf(false) }
    val follows = remember(push, server, status) {
        SessionFollows(server, status, { setup = true }) { node, session, follow ->
            push.setFollowing(server, node, session, follow) { Toast.makeText(context, it, Toast.LENGTH_LONG).show() }
        }
    }
    if (status.serverId == server.id && status.registered && status.follows.isNotEmpty()) LaunchedEffect(push, server) {
        while (true) {
            delay(FOLLOW_CHECK_MS)
            push.checkFollows(server)
        }
    }
    CompositionLocalProvider(LocalSessionFollows provides follows, content = content)
    if (setup && status.serverId == server.id) ModalBottomSheet(onDismissRequest = { setup = false }) {
        Column(Modifier.fillMaxWidth().padding(horizontal = 20.dp)) {
            Column(Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text("Notifications for ${server.name}", style = MaterialTheme.typography.titleLarge)
                if (status.registered) Text("Notifications are on. Press and hold a session, then choose Follow live progress.")
                else {
                    status.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                    if (status.loading) LinearProgressIndicator(Modifier.fillMaxWidth()) else Registration(push, status)
                }
            }
            TextButton({ setup = false }, Modifier.align(Alignment.End)) { Text("Close") }
        }
    }
}

@Composable
internal fun FollowControl(session: Session) {
    val action = LocalSessionFollows.current?.action(session) ?: return
    IconButton(action.click, enabled = action.enabled) {
        if (action.following) Icon(Icons.Rounded.NotificationsActive, action.label, tint = MaterialTheme.colorScheme.primary)
        else Icon(Icons.Rounded.NotificationsNone, action.label)
    }
}

private fun Context.settings(promotion: Boolean = false, channel: AlertChannel? = null) {
    val pages = buildList {
        if (channel != null && Build.VERSION.SDK_INT >= 26) add(Intent(Settings.ACTION_CHANNEL_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_CHANNEL_ID, channel.id))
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
internal fun NotificationSetup(push: PushManager, hub: String, settings: () -> Unit) {
    val status by push.status.collectAsStateWithLifecycle()
    val enable = rememberEnableAlerts(push, status.serverId) { granted ->
        if (granted) settings() else push.decline()
    }
    if (!status.offer) return
    NotificationOffer(hub, status.channels, push::decline) { service ->
        if (service != null) enable(service) else {
            push.decline()
            settings()
        }
    }
}

@Composable
internal fun NotificationOffer(hub: String, channels: List<PushChannel>, decline: () -> Unit, select: (PushChannel?) -> Unit) {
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
                Text(hub, style = MaterialTheme.typography.titleMedium)
                Text("Get notified when a session needs your input or finishes while you’re away. $explanation")
                if (choosing) channels.forEach { option ->
                    Button({ select(option) }, Modifier.fillMaxWidth()) { Text("Use ${option.name}") }
                }
                Text("To change this later, tap the hub name, then Settings and Notifications.")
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
    var promotion by remember { mutableStateOf("") }
    LifecycleResumeEffect(Unit) {
        promotion = promotionStatus(context)
        onPauseOrDispose { }
    }
    HorizontalDivider()
    Text("Live progress", style = MaterialTheme.typography.titleMedium)
    Text("Press and hold a session or tap the bell in a chat to follow one turn in Android notifications. If the session is idle, the turn must start within two minutes. You can follow up to eight sessions per hub.", style = MaterialTheme.typography.bodyMedium)
    Preference("Follow turns I start on this phone", follow) { follow = it; store.followTurns = it }
    if (promotion == "blocked") TextButton({ context.settings(true) }) { Text("Allow live updates in Android settings") }
}

@Composable
private fun rememberEnableAlerts(push: PushManager, serverId: String?, result: (Boolean) -> Unit): (PushChannel) -> Unit {
    val context = LocalContext.current
    var channel by rememberSaveable(serverId) { mutableStateOf<String?>(null) }
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        val selected = channel ?: return@rememberLauncherForActivityResult
        channel = null
        if (serverId == push.status.value.serverId) {
            if (granted) push.enable(selected)
            result(granted)
        }
    }
    return { option ->
        when {
            serverId != push.status.value.serverId -> Unit
            NotificationManagerCompat.from(context).areNotificationsEnabled() -> {
                push.enable(option.id)
                result(true)
            }
            Build.VERSION.SDK_INT >= 33 -> {
                channel = option.id
                permission.launch(Manifest.permission.POST_NOTIFICATIONS)
            }
            else -> context.settings()
        }
    }
}

@Composable
private fun Registration(push: PushManager, status: PushStatus) {
    val context = LocalContext.current
    var change by remember { mutableStateOf<PushChannel?>(null) }
    var denied by remember { mutableStateOf(false) }
    val request = rememberEnableAlerts(push, status.serverId) { denied = !it }
    fun enable(option: PushChannel) {
        if (denied && !NotificationManagerCompat.from(context).areNotificationsEnabled()) context.settings() else request(option)
    }
    if (denied) TextButton({ context.settings() }) { Text("Allow notifications in Android settings") }
    if (status.channels.isEmpty()) {
        Text("No push service found. Install a UnifiedPush distributor such as ntfy, then check again.")
        OutlinedButton(push::sync) { Text("Check again") }
    } else {
        Text("Get alerts when a session needs you or finishes. The push service carries encrypted alerts for all hubs on this phone.")
        val switching = status.channels.any { it.saved }
        status.channels.forEach { option ->
            Button({ if (switching && !option.saved) change = option else enable(option) }) { Text("Use ${option.name}") }
        }
    }
    change?.let { option ->
        ConfirmSetting("Switch to ${option.name}?", "This changes the push service for every hub on this phone. Alerts may pause while they reconnect.",
            "Switch", { change = null }) { enable(option) }
    }
}

@Composable
internal fun Notifications(push: PushManager, hub: String) {
    val context = LocalContext.current
    val status by push.status.collectAsStateWithLifecycle()
    var allowed by remember { mutableStateOf(false) }
    var blocked by remember { mutableStateOf(emptySet<String>()) }
    var disable by remember { mutableStateOf(false) }
    LifecycleResumeEffect(Unit) {
        allowed = NotificationManagerCompat.from(context).areNotificationsEnabled()
        val manager = context.getSystemService(NotificationManager::class.java)
        blocked = buildSet {
            if (Build.VERSION.SDK_INT >= 26) manager.notificationChannels.filter { it.importance == NotificationManager.IMPORTANCE_NONE }.forEach { add(it.id) }
            if (Build.VERSION.SDK_INT >= 28) manager.notificationChannelGroups.filter { it.isBlocked }.forEach { add(it.id) }
        }
        onPauseOrDispose { }
    }
    val service = status.channels.find { it.saved }
    if (status.loading) LinearProgressIndicator(Modifier.fillMaxWidth())
    if (!allowed && status.enabled) Text("Android is blocking notifications. Allow them in system settings.")
    status.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
    status.message?.let { Text(it) }
    if (status.registered) {
        Text("Session alerts via ${service?.name ?: "the push service"}", style = MaterialTheme.typography.titleMedium)
        DeliverySettings()
    } else if (!status.loading) Registration(push, status)
    if (status.enabled) TextButton({ disable = true }) { Text("Turn off for this hub") }
    if (status.registered && allowed) {
        var testing by remember { mutableStateOf(false) }
        if (!testing) TextButton({ testing = true }) { Text("Missing alerts?") }
        else if (CategoryGroup.Other.id in blocked) Text("Turn on Other in Android notification settings to receive a test.")
        else if (AlertChannel.Tests.id in blocked) TextButton({ context.settings(channel = AlertChannel.Tests) }) { Text("Allow test notifications in Android settings") }
        else OutlinedButton(push::test, enabled = !status.loading) { Text("Send test notification") }
    }
    HorizontalDivider()
    if (allowed && Build.VERSION.SDK_INT >= 26) NotificationCategories(blocked) { context.settings(channel = it) }
    OutlinedButton({ context.settings() }) { Text("Android notification settings") }
    if (disable) ConfirmSetting("Turn off alerts for $hub?", "This also removes its live progress cards. Other hubs won’t change.",
        "Turn off", { disable = false }, push::disable)
}

@Composable
internal fun NotificationCategories(blocked: Set<String>, open: (AlertChannel?) -> Unit) {
    Text("Notification categories", style = MaterialTheme.typography.titleMedium)
    Text("Choose sounds, vibration and which alerts you receive across all hubs on this phone.", style = MaterialTheme.typography.bodyMedium)
    Column {
        for (group in CategoryGroup.entries) {
            var expanded by rememberSaveable { mutableStateOf(false) }
            val disabled = group.id in blocked
            val categories = AlertChannel.entries.filter { it.group == group }
            val off = categories.count { it.id in blocked }
            Row(Modifier.fillMaxWidth().heightIn(min = 52.dp)
                .clickable(role = Role.Button) { if (disabled) open(null) else expanded = !expanded }
                .semantics { if (!disabled) stateDescription = if (expanded) "Expanded" else "Collapsed" },
                verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Text(group.label, Modifier.weight(1f), style = MaterialTheme.typography.titleSmall)
                if (disabled || off > 0) Text(if (disabled) "Off" else "$off off", color = MaterialTheme.colorScheme.onSurfaceVariant)
                Icon(when {
                    disabled -> Icons.AutoMirrored.Rounded.OpenInNew
                    expanded -> Icons.Rounded.ExpandLess
                    else -> Icons.Rounded.ExpandMore
                }, null)
            }
            if (expanded && !disabled) for (category in categories) {
                Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable(role = Role.Button) { open(category) }.padding(start = 16.dp),
                    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text(category.label, Modifier.weight(1f))
                    if (category.id in blocked) Text("Off", color = MaterialTheme.colorScheme.onSurfaceVariant)
                    Icon(Icons.AutoMirrored.Rounded.OpenInNew, null, Modifier.size(18.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
        }
    }
}

@Composable
internal fun Preference(label: String, checked: Boolean, enabled: Boolean = true, change: (Boolean) -> Unit) {
    Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).toggleable(checked, enabled, role = Role.Switch, onValueChange = change), verticalAlignment = Alignment.CenterVertically) {
        Text(label, Modifier.weight(1f).padding(end = 16.dp))
        Switch(checked, null, enabled = enabled)
    }
}
