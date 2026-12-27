package ai.caudra.android

import ai.caudra.android.network.Server
import ai.caudra.android.spaces.SPACES
import android.content.Context
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Hub
import androidx.compose.material.icons.rounded.Layers
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.content.edit

private const val MAX_NICKNAME = 40

internal enum class HubColor(val ink: Color, val surface: Color) {
    Violet(Color(0xFF493394), Color(0xFFE2DAFF)),
    Blue(Color(0xFF184D87), Color(0xFFD4E7FF)),
    Teal(Color(0xFF145954), Color(0xFFC9EEE6)),
    Green(Color(0xFF315B27), Color(0xFFDAEFCC)),
    Amber(Color(0xFF75420D), Color(0xFFFFE3BD)),
    Rose(Color(0xFF882D4E), Color(0xFFFFD8E4));

    companion object {
        fun default(id: String) = entries[Math.floorMod(id.hashCode(), entries.size)]
    }
}

internal data class HubProfile(val nickname: String = "", val color: HubColor? = null)

internal class HubProfiles(context: Context) {
    private val store = context.getSharedPreferences("hub-appearance", Context.MODE_PRIVATE)
    private val changes = mutableStateMapOf<String, HubProfile>()

    operator fun get(id: String): HubProfile {
        changes[id]?.let { return it }
        val color = store.getString("color.$id", null)
        return HubProfile(store.getString("name.$id", null).orEmpty(), HubColor.entries.find { it.name == color })
    }

    fun update(id: String, profile: HubProfile) {
        store.edit {
            putString("name.$id", profile.nickname.ifBlank { null })
            putString("color.$id", profile.color?.name)
        }
        changes[id] = profile
    }

    fun display(server: Server): Server {
        val nickname = this[server.id].nickname
        return if (nickname.isBlank()) server else server.copy(name = nickname)
    }
    fun color(server: Server) = this[server.id].color ?: HubColor.default(server.id)
}

@Composable
internal fun HubAvatar(name: String, color: HubColor, compact: Boolean = false, active: Boolean = false) {
    Box(Modifier.size(if (compact) 28.dp else 40.dp).background(color.surface, CircleShape).clearAndSetSemantics {},
        contentAlignment = Alignment.Center) {
        if (active || name.isBlank()) Icon(Icons.Rounded.Hub, null, tint = color.ink)
        else Text(name.trimStart().let { it.take(Character.charCount(it.codePointAt(0))) }.uppercase(), color = color.ink,
            style = if (compact) MaterialTheme.typography.labelMedium else MaterialTheme.typography.titleMedium, maxLines = 1)
    }
}

@Composable
private fun HubAction(icon: ImageVector, label: String, click: () -> Unit, primary: Boolean = false) {
    val colors = MaterialTheme.colorScheme
    Row(Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = click).heightIn(min = 56.dp).padding(horizontal = 24.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(16.dp)) {
        Box(Modifier.size(40.dp), contentAlignment = Alignment.Center) {
            Icon(icon, null, tint = if (primary) colors.primary else colors.onSurfaceVariant)
        }
        Text(label, color = if (primary) colors.primary else colors.onSurface, style = MaterialTheme.typography.titleMedium)
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun HubSwitcher(
    state: HubState, current: Server, profiles: HubProfiles, lastOrigin: (Server) -> String?, dismiss: () -> Unit,
    select: (Server) -> Unit, reconnect: () -> Unit, spaces: (() -> Unit)?, settings: () -> Unit, add: () -> Unit, lock: (() -> Unit)?,
) {
    val others = state.servers.filterNot { it.id == current.id }
    val names = state.servers.map(profiles::display)
    val colors = MaterialTheme.colorScheme
    @Composable fun RowScope.Identity(server: Server, active: Boolean) {
        val display = profiles.display(server)
        val label = display.label(names)
        HubAvatar(display.name, profiles.color(server), active = active)
        Column(Modifier.weight(1f)) {
            Text(label, style = if (active) MaterialTheme.typography.titleLarge else MaterialTheme.typography.titleMedium)
            if (active) Text(when {
                state.offline -> "Offline"
                state.live -> "Connected"
                else -> "Connecting…"
            }, style = MaterialTheme.typography.bodyMedium)
            if (label != display.name) lastOrigin(server)?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
        }
    }
    @Composable fun Actions() {
        HorizontalDivider(Modifier.padding(horizontal = 24.dp, vertical = 6.dp))
        if (spaces != null) HubAction(Icons.Rounded.Layers, SPACES, spaces)
        HubAction(Icons.Rounded.Settings, "Settings", settings)
        if (lock != null) HubAction(Icons.Rounded.Lock, "Lock now", lock)
        HubAction(Icons.Rounded.Add, "Connect another hub", add, primary = true)
    }
    ModalBottomSheet(onDismissRequest = dismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        BoxWithConstraints(Modifier.fillMaxWidth().padding(bottom = 8.dp)) {
            val pinned = maxHeight > 420.dp * LocalDensity.current.fontScale.coerceAtLeast(1f)
            Column {
                LazyColumn(Modifier.weight(1f, fill = false)) {
                    item {
                        Surface(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 6.dp), shape = MaterialTheme.shapes.extraLarge,
                            color = colors.primaryContainer, contentColor = colors.onPrimaryContainer) {
                            Column(Modifier.padding(horizontal = 16.dp, vertical = 12.dp)) {
                                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                                    Identity(current, true)
                                    if (others.isNotEmpty()) Icon(Icons.Rounded.Check, "Selected")
                                }
                                if (state.offline) TextButton(reconnect, Modifier.align(Alignment.End)) {
                                    ActionLabel(Icons.Rounded.Refresh, "Reconnect")
                                }
                            }
                        }
                    }
                    if (others.isNotEmpty()) item {
                        Text("Switch hub", Modifier.padding(start = 28.dp, top = 14.dp, bottom = 6.dp).semantics { heading() },
                            color = colors.onSurfaceVariant, style = MaterialTheme.typography.labelLarge)
                    }
                    items(others, key = { it.id }) { server ->
                        Row(Modifier.fillMaxWidth().clickable(role = Role.Button) { select(server) }.heightIn(min = 60.dp)
                            .padding(horizontal = 24.dp, vertical = 8.dp), horizontalArrangement = Arrangement.spacedBy(16.dp),
                            verticalAlignment = Alignment.CenterVertically) { Identity(server, false) }
                    }
                    if (!pinned) item { Actions() }
                }
                if (pinned) Actions()
            }
        }
    }
}

@Composable
internal fun HubAppearance(server: Server, profiles: HubProfiles) {
    val current = profiles[server.id]
    var editing by rememberSaveable { mutableStateOf(false) }
    Row(Modifier.fillMaxWidth().clickable(role = Role.Button) { editing = true }.padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(16.dp)) {
        HubAvatar(profiles.display(server).name, profiles.color(server))
        Column(Modifier.weight(1f)) {
            Text("Nickname and color", style = MaterialTheme.typography.titleMedium)
            Text("Hub name: ${server.name}", style = MaterialTheme.typography.bodyMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
        }
    }
    if (!editing) return
    var nickname by rememberSaveable { mutableStateOf(current.nickname) }
    var color by rememberSaveable { mutableStateOf(profiles.color(server)) }
    AlertDialog(onDismissRequest = { editing = false }, title = { Text("Nickname and color") },
        text = { Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("Only this phone uses these settings. The hub’s name stays ${server.name}.")
            OutlinedTextField(nickname, { if (it.length <= MAX_NICKNAME) nickname = it }, Modifier.fillMaxWidth(),
                singleLine = true, label = { Text("Nickname") }, placeholder = { Text(server.name) })
            FlowRow(Modifier.selectableGroup()) {
                for (choice in HubColor.entries) {
                    Box(Modifier.size(48.dp).selectable(choice == color, role = Role.RadioButton) { color = choice }
                        .semantics { contentDescription = choice.name }.padding(6.dp).background(choice.surface, CircleShape),
                        contentAlignment = Alignment.Center) {
                        if (choice == color) Icon(Icons.Rounded.Check, null, tint = choice.ink)
                    }
                }
            }
            TextButton({ nickname = ""; color = HubColor.default(server.id) }) { Text("Reset to defaults") }
        } }, confirmButton = { TextButton({
            profiles.update(server.id, HubProfile(nickname.trim().takeUnless { it == server.name }.orEmpty(), color.takeUnless { it == HubColor.default(server.id) }))
            editing = false
        }) { Text("Save") } }, dismissButton = { TextButton({ editing = false }) { Text("Cancel") } })
}
