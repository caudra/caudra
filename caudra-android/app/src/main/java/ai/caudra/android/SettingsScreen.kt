package ai.caudra.android

import ai.caudra.android.network.vault
import ai.caudra.android.notifications.LiveProgressSettings
import ai.caudra.android.notifications.Preference
import ai.caudra.android.notifications.PushStatus
import ai.caudra.push.LiveCards
import ai.caudra.push.LiveStore
import ai.caudra.push.Previews
import android.app.NotificationManager
import android.content.Context
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.ChatBubbleOutline
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material.icons.rounded.NotificationsNone
import androidx.compose.material.icons.rounded.Palette
import androidx.compose.material.icons.rounded.Remove
import androidx.compose.material.icons.rounded.Shield
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.VerticalDivider
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.paneTitle
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.edit

private const val THEME = "theme"
private const val ANIMATE = "animate-replies"
private const val SIZE = "terminal-size"
private const val SCREEN_SECURITY = "screen-security"
private const val DEFAULT_SIZE = 13
internal val terminalSizes = 7..32
internal val LocalPhone = compositionLocalOf { PhoneOptions() }

internal enum class ThemeChoice(val label: String) { System("Use device theme"), Light("Light"), Dark("Dark") }
internal data class PhoneOptions(
    val theme: ThemeChoice = ThemeChoice.System,
    val animateReplies: Boolean = true,
    val terminalSize: Int = DEFAULT_SIZE,
    val screenSecurity: Boolean = false,
)

internal class PhonePreferences(context: Context) {
    private val store = context.getSharedPreferences("phone", Context.MODE_PRIVATE)
    var value by mutableStateOf(PhoneOptions(
        ThemeChoice.entries.find { it.name == store.getString(THEME, null) } ?: ThemeChoice.System,
        store.getBoolean(ANIMATE, true), store.getInt(SIZE, DEFAULT_SIZE).coerceIn(terminalSizes),
        store.getBoolean(SCREEN_SECURITY, false),
    ))
        private set

    fun update(next: PhoneOptions) {
        require(next.terminalSize in terminalSizes)
        store.edit {
            putString(THEME, next.theme.name)
            putBoolean(ANIMATE, next.animateReplies)
            putInt(SIZE, next.terminalSize)
            putBoolean(SCREEN_SECURITY, next.screenSecurity)
        }
        value = next
    }
}

private enum class Page(val title: String, val icon: ImageVector) {
    Appearance("Appearance", Icons.Rounded.Palette), Chat("Chat", Icons.Rounded.ChatBubbleOutline),
    Terminal("Terminal", Icons.Rounded.Terminal), Lock("App lock", Icons.Rounded.Lock), Notifications("Notifications", Icons.Rounded.NotificationsNone),
    Privacy("Privacy", Icons.Rounded.Shield), Storage("Storage", Icons.Rounded.Folder), Connection("Connection", Icons.Rounded.Computer),
}

@Composable
internal fun SettingsScreen(
    computer: String, offline: Boolean, origin: String?, push: PushStatus, previews: Boolean,
    update: (PhoneOptions) -> Unit, keep: (Boolean) -> Unit, reconnect: () -> Unit, forget: () -> Unit,
    alerts: Boolean, close: () -> Unit, notifications: @Composable () -> Unit,
) {
    val phone = LocalPhone.current
    val access by LocalContext.current.vault.access.collectAsState()
    var selected by rememberSaveable { mutableStateOf(if (alerts) Page.Notifications else null) }
    val scroll = rememberScrollState()
    Surface(Modifier.fillMaxSize()) {
        BoxWithConstraints(Modifier.fillMaxSize().safeDrawingPadding()) {
            val wide = maxWidth >= 840.dp
            val page = selected ?: Page.Appearance.takeIf { wide }
            val back = { if (!wide && selected != null && !alerts) selected = null else close() }
            BackHandler(onBack = back)
            Column(Modifier.align(Alignment.TopCenter).widthIn(max = 1120.dp).fillMaxSize()) {
                Row(Modifier.padding(8.dp), verticalAlignment = Alignment.CenterVertically) {
                    IconButton(back) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
                    Title(if (wide || page == null) "Settings" else page.title)
                }
                Row(Modifier.weight(1f)) {
                    if (wide || page == null) {
                        Column(Modifier.then(if (wide) Modifier.width(344.dp) else Modifier.fillMaxWidth())
                            .verticalScroll(scroll).padding(horizontal = 12.dp, vertical = 8.dp).selectableGroup()) {
                            Group("This phone")
                            Choice(Page.Appearance, phone.theme.label, page) { selected = it }
                            Choice(Page.Chat, if (phone.animateReplies) "Animated replies" else "Reply animation off", page) { selected = it }
                            Choice(Page.Terminal, "${phone.terminalSize} sp", page) { selected = it }
                            Choice(Page.Lock, if (access.enabled) access.delay.label else "Off", page) { selected = it }
                            Choice(Page.Privacy, "Screen security and notification previews", page) { selected = it }
                            Group("Computer · $computer")
                            val delivery = when {
                                push.error != null -> "Needs attention"
                                push.registered -> push.channels.find { it.saved }?.name ?: "On"
                                push.loading -> "Checking…"
                                push.enabled -> "Setup needed"
                                else -> "Off"
                            }
                            Choice(Page.Notifications, delivery, page) { selected = it }
                            Choice(Page.Storage, if (previews) "Offline previews on" else "Offline previews off", page) { selected = it }
                            Choice(Page.Connection, if (offline) "Offline" else "Manage computer", page) { selected = it }
                        }
                    }
                    if (wide) VerticalDivider()
                    if (page != null) key(page) {
                        Column(Modifier.weight(1f).fillMaxHeight().semantics { paneTitle = page.title }
                            .verticalScroll(rememberScrollState()).padding(horizontal = 24.dp, vertical = 12.dp),
                            verticalArrangement = Arrangement.spacedBy(12.dp)) {
                            if (wide) Title(page.title)
                            val local = page != Page.Notifications && page != Page.Storage && page != Page.Connection
                            Text(if (local) "This phone" else "Computer · $computer", color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.titleSmall)
                            when (page) {
                                Page.Appearance -> Column(Modifier.selectableGroup()) {
                                    for (theme in ThemeChoice.entries) {
                                        val chosen = phone.theme == theme
                                        Row(Modifier.fillMaxWidth().heightIn(min = 56.dp).selectable(chosen, role = Role.RadioButton) {
                                            update(phone.copy(theme = theme))
                                        }, verticalAlignment = Alignment.CenterVertically) {
                                            RadioButton(chosen, onClick = null)
                                            Text(theme.label, Modifier.padding(start = 16.dp))
                                        }
                                    }
                                }
                                Page.Chat -> {
                                    Preference("Animate new replies", phone.animateReplies) { update(phone.copy(animateReplies = it)) }
                                    LiveProgressSettings()
                                }
                                Page.Terminal -> TerminalSize(phone.terminalSize) { update(phone.copy(terminalSize = it)) }
                                Page.Lock -> LockSettings(access)
                                Page.Notifications -> notifications()
                                Page.Privacy -> PrivacySettings(access.enabled, phone, update)
                                Page.Storage -> OfflinePreviews(computer, previews, keep)
                                Page.Connection -> Connection(computer, origin, offline, reconnect, forget)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun Title(label: String) {
    Text(label, Modifier.semantics { heading() }, style = MaterialTheme.typography.headlineSmall)
}

@Composable
private fun Group(label: String) {
    Text(label, Modifier.padding(start = 16.dp, top = 16.dp, bottom = 8.dp).semantics { heading() },
        style = MaterialTheme.typography.titleSmall, color = MaterialTheme.colorScheme.primary)
}

@Composable
private fun Choice(page: Page, value: String, current: Page?, open: (Page) -> Unit) {
    val colors = MaterialTheme.colorScheme
    val chosen = current == page
    Row(Modifier.fillMaxWidth().clip(RoundedCornerShape(20.dp)).background(if (chosen) colors.primaryContainer else Color.Transparent)
        .selectable(chosen, role = Role.Button) { open(page) }.padding(horizontal = 16.dp, vertical = 13.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(20.dp)) {
        Icon(page.icon, null, tint = if (chosen) colors.primary else colors.onSurfaceVariant)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(page.title, style = MaterialTheme.typography.titleMedium)
            Text(value, style = MaterialTheme.typography.bodyMedium, color = colors.onSurfaceVariant)
        }
    }
}

@Composable
private fun PrivacySettings(appLock: Boolean, phone: PhoneOptions, update: (PhoneOptions) -> Unit) {
    val context = LocalContext.current
    val store = remember { LiveStore(context) }
    var previews by remember { mutableStateOf(store.previews) }
    var pending by remember { mutableStateOf<Previews?>(null) }
    Preference("Screen security", appLock || phone.screenSecurity, enabled = !appLock) { update(phone.copy(screenSecurity = it)) }
    Text("Block screenshots and hide Caudra in Recents and screen recordings.", style = MaterialTheme.typography.bodyMedium)
    Text("Notification previews", Modifier.semantics { heading() }, style = MaterialTheme.typography.titleMedium)
    if (appLock) {
        Text("App lock keeps screen security on and hides notification titles and details. Your choices apply again if you turn off app lock.")
        return
    }
    fun select(next: Previews) {
        store.previews = next
        if (next > previews) LiveCards.clearPreviews(context)
        previews = next
    }
    Column(Modifier.selectableGroup()) {
        for (option in Previews.entries) {
            val chosen = previews == option
            Row(Modifier.fillMaxWidth().heightIn(min = 52.dp).selectable(chosen, role = Role.RadioButton) {
                if (option > previews && context.getSystemService(NotificationManager::class.java).activeNotifications.isNotEmpty()) {
                    pending = option
                } else select(option)
            }, verticalAlignment = Alignment.CenterVertically) {
                RadioButton(chosen, onClick = null)
                Text(option.label, Modifier.padding(start = 16.dp))
            }
        }
    }
    Text(if (previews == Previews.Full) "Notifications can show replies, requests and the current task."
        else "Live updates still show progress counts. Open Caudra to read replies and answer requests.",
        style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    pending?.let { next ->
        ConfirmSetting("Clear current notifications?", "Caudra will clear existing alerts and live updates so they no longer show private text. You’ll keep following the same sessions.",
            "Clear and apply", { pending = null }) { select(next) }
    }
}

@Composable
private fun TerminalSize(size: Int, change: (Int) -> Unit) {
    Text("Default text size", style = MaterialTheme.typography.titleMedium)
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(16.dp)) {
        IconButton({ change(size - 1) }, enabled = size > terminalSizes.first) { Icon(Icons.Rounded.Remove, "Smaller text") }
        Text("$size sp")
        IconButton({ change(size + 1) }, enabled = size < terminalSizes.last) { Icon(Icons.Rounded.Add, "Larger text") }
    }
    Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(16.dp), color = MaterialTheme.colorScheme.surfaceContainer) {
        Text("$ git status\nOn branch main", Modifier.padding(16.dp), fontFamily = remember { FontFamily(Font(R.font.jetbrains_mono_nl)) },
            fontSize = size.sp, lineHeight = (size * 1.4f).sp)
    }
    Text("Pinch to zoom in an open terminal without changing this default.", style = MaterialTheme.typography.bodyMedium)
    if (size != DEFAULT_SIZE) TextButton({ change(DEFAULT_SIZE) }) { Text("Reset to $DEFAULT_SIZE sp") }
}

@Composable
private fun OfflinePreviews(computer: String, enabled: Boolean, keep: (Boolean) -> Unit) {
    var confirm by remember { mutableStateOf(false) }
    Preference("Keep offline previews", enabled) { if (it) keep(true) else confirm = true }
    Text("Save recent session titles, project names and message previews on this phone so you can read them offline.")
    if (confirm) ConfirmSetting("Remove offline previews?", "This clears previews from $computer on this phone. Your chats and queued messages stay where they are.",
        "Remove", { confirm = false }) { keep(false) }
}

@Composable
private fun Connection(computer: String, origin: String?, offline: Boolean, reconnect: () -> Unit, forget: () -> Unit) {
    var confirm by remember { mutableStateOf(false) }
    if (offline) {
        Text("Can’t reach this computer. Check that Caudra is running and this phone can reach it.")
        Button(reconnect) { Text("Reconnect") }
    }
    if (origin != null) {
        Text("Last address", style = MaterialTheme.typography.titleMedium)
        Text(origin)
    }
    TextButton({ confirm = true }) { Text("Forget this computer", color = MaterialTheme.colorScheme.error) }
    if (confirm) ConfirmSetting("Forget $computer?", "This removes the connection, drafts and queued messages from this phone. You’ll need a new code to connect again.",
        "Forget", { confirm = false }, forget)
}

@Composable
internal fun ConfirmSetting(title: String, message: String, action: String, dismiss: () -> Unit, confirm: () -> Unit) {
    AlertDialog(onDismissRequest = dismiss, title = { Text(title) }, text = { Text(message) },
        confirmButton = { TextButton({ dismiss(); confirm() }) { Text(action) } },
        dismissButton = { TextButton(dismiss) { Text("Cancel") } })
}
