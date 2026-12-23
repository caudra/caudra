package ai.caudra.android.chat

import ai.caudra.android.network.Session
import ai.caudra.android.notifications.SessionAlerts
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.RadioButtonChecked
import androidx.compose.material.icons.rounded.RadioButtonUnchecked
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material.icons.rounded.Warning
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

private const val CONTROLS_TITLE = "Controls"
private const val START_NOTE = "This device remembers these choices for new chats on this node."
private const val SETTINGS_NOTE = "Changes apply to the next prompt."
private const val ELEVATED_NOW = "Permissions are elevated: "
private const val ELEVATED_LABEL = "Elevated"
private const val BACK = "Back"
private const val SEARCH = "Search"
private const val NO_MATCHES = "No matching choices."
private const val RAISE_TITLE = "Raise permissions to "
private const val RAISE_WARNING = "Tool calls that would ask first may run without your review."
private const val RAISE_CONFIRM = "Use "
private const val CANCEL_LABEL = "Cancel"
private const val QUESTION_MARK = "?"

private fun hiddenNote(count: Int): String = "… $count more not shown here"

private fun settingsHiddenNote(count: Int): String = "$count more settings not shown here"

@Composable
internal fun ControlsButton(controls: ChatControls, summary: String, open: () -> Unit, modifier: Modifier = Modifier, compact: Boolean = false) {
    val label = when {
        !compact -> summary
        controls.elevated -> ELEVATED_LABEL
        else -> CONTROLS_TITLE
    }
    TextButton(open, modifier.semantics { if (compact) stateDescription = summary }) {
        Icon(Icons.Rounded.Tune, "Session controls", Modifier.size(18.dp))
        Text(label, Modifier.padding(start = 8.dp), maxLines = 1, overflow = TextOverflow.Ellipsis,
            color = if (controls.elevated) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.primary)
    }
}

private fun ChatState.controlsNote(controls: ChatControls) = when {
    controls.options.isEmpty() -> "This session doesn't offer settings here."
    sessionId == null -> START_NOTE
    configuring -> "Saving changes…"
    stopping -> "Wait for the turn to stop before changing settings."
    running || asks.isNotEmpty() -> "Model and effort changes apply to the next prompt. Change mode and permissions when the session is idle."
    else -> SETTINGS_NOTE
}

@Composable
internal fun ControlsSheet(controls: ChatControls, state: ChatState, dismiss: () -> Unit, change: (String, String) -> Unit, session: Session? = null) =
    ControlsSheet(controls, state.controlsNote(controls), state::canConfigure, state.configuring, state.notice, dismiss, change, session)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ControlsSheet(
    controls: ChatControls, note: String, ready: (String) -> Boolean, saving: Boolean, notice: String?,
    dismiss: () -> Unit, change: (String, String) -> Unit, session: Session? = null,
) {
    var notifications by remember(session?.node, session?.id) { mutableStateOf(false) }
    var openId by rememberSaveable { mutableStateOf<String?>(null) }
    var raising by remember { mutableStateOf<Pair<String, String>?>(null) }
    val open = openId?.let(controls::option)
    ModalBottomSheet(onDismissRequest = dismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        BackHandler(open != null || notifications) { openId = null; notifications = false }
        Column(Modifier.fillMaxWidth().imePadding()) {
            if (saving) LinearProgressIndicator(modifier = Modifier.fillMaxWidth().padding(horizontal = 20.dp))
            if (notifications && session != null) {
                SessionAlerts(session) { notifications = false }
            } else if (open == null) {
                Overview(controls, note, ready, notice, if (session == null) null else ({ notifications = true })) { openId = it }
            } else {
                Choices(controls, open, !ready(open.id), { openId = null }) { value ->
                    if (controls.elevates(open.id, value)) raising = open.id to value
                    else {
                        change(open.id, value)
                        openId = null
                    }
                }
            }
        }
        raising?.let { (id, value) ->
            val option = controls.option(id) ?: return@let
            val choice = option.choice(value)?.takeIf { controls.elevates(id, value) } ?: return@let
            RaiseDialog(option, choice, !ready(option.id), { raising = null }) {
                raising = null
                openId = null
                change(id, value)
            }
        }
    }
}

@Composable
private fun RaiseDialog(option: ControlOption, choice: ControlChoice, busy: Boolean, cancel: () -> Unit, confirm: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    AlertDialog(
        onDismissRequest = cancel,
        icon = { Icon(Icons.Rounded.Warning, null, tint = colors.error) },
        title = { Text(RAISE_TITLE + choice.name + QUESTION_MARK) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                choice.description?.let { Text(it, style = MaterialTheme.typography.bodyLarge) }
                Text(RAISE_WARNING, style = MaterialTheme.typography.bodyMedium)
                option.description?.let { ControlNote(it) }
            }
        },
        confirmButton = {
            Button(confirm, enabled = !busy, colors = ButtonDefaults.buttonColors(containerColor = colors.error, contentColor = colors.onError)) {
                Text(RAISE_CONFIRM + choice.name)
            }
        },
        dismissButton = { TextButton(cancel) { Text(CANCEL_LABEL) } },
    )
}

@Composable
private fun Overview(
    controls: ChatControls, note: String, ready: (String) -> Boolean, notice: String?, notifications: (() -> Unit)?, open: (String) -> Unit,
) {
    LazyColumn(Modifier.fillMaxWidth(), contentPadding = PaddingValues(horizontal = 20.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp)) {
        item { Text(CONTROLS_TITLE, style = MaterialTheme.typography.titleLarge) }
        if (controls.elevated) item { ElevatedBanner(controls) }
        if (notifications != null) item { TextButton(notifications) { Text("Notifications") } }
        notice?.let { item { Text(it, color = MaterialTheme.colorScheme.error) } }
        item { ControlNote(note) }
        controls.pendingMode?.let { pending -> item { ControlNote(pending.text) } }
        items(controls.options, key = { it.id }) { option ->
            OptionRow(option, controls.elevates(option.id, option.current), !ready(option.id)) { open(option.id) }
        }
        controls.omitted?.let { count -> item { ControlNote(settingsHiddenNote(count)) } }
    }
}

@Composable
private fun ElevatedBanner(controls: ChatControls) {
    val colors = MaterialTheme.colorScheme
    val permissions = controls.option(PERMISSIONS_OPTION)
    Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(16.dp), color = colors.errorContainer, contentColor = colors.onErrorContainer) {
        Row(Modifier.padding(14.dp), horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
            Icon(Icons.Rounded.Warning, null, Modifier.size(20.dp))
            Column {
                Text(ELEVATED_NOW + controls.permissionsName, style = MaterialTheme.typography.titleSmall)
                permissions?.choice(permissions.current)?.description?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
            }
        }
    }
}

@Composable
private fun OptionRow(option: ControlOption, elevated: Boolean, busy: Boolean, open: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(16.dp))
            .background(colors.surfaceContainerHigh)
            .clickable(enabled = !busy, role = Role.Button, onClick = open)
            .padding(horizontal = 14.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Column(Modifier.weight(1f)) {
            Text(option.name, style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant)
            Text(option.currentName, style = MaterialTheme.typography.bodyLarge, color = if (elevated) colors.error else colors.onSurface)
        }
        if (elevated) ElevatedMark()
        Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, tint = colors.onSurfaceVariant)
    }
}

/** The choices of one [option] on a sheet of their own. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ChoiceSheet(controls: ChatControls, option: ControlOption, dismiss: () -> Unit, pick: (String) -> Unit) {
    ModalBottomSheet(onDismissRequest = dismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        Column(Modifier.fillMaxWidth().imePadding()) { Choices(controls, option, busy = false, dismiss, pick) }
    }
}

@Composable
private fun Choices(controls: ChatControls, option: ControlOption, busy: Boolean, back: () -> Unit, pick: (String) -> Unit) {
    var query by rememberSaveable(option.id) { mutableStateOf("") }
    val groups = if (option.searchable) option.matching(query) else option.groups
    Row(Modifier.fillMaxWidth().padding(horizontal = 8.dp), verticalAlignment = Alignment.CenterVertically) {
        IconButton(back) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, BACK) }
        Text(option.name, Modifier.weight(1f), style = MaterialTheme.typography.titleLarge)
    }
    if (option.searchable) {
        OutlinedTextField(
            query,
            { query = it },
            Modifier.fillMaxWidth().padding(horizontal = 20.dp),
            placeholder = { Text(SEARCH) },
            leadingIcon = { Icon(Icons.Rounded.Search, null) },
            singleLine = true,
        )
    }
    LazyColumn(Modifier.fillMaxWidth(), contentPadding = PaddingValues(horizontal = 20.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp)) {
        option.description?.let { item { ControlNote(it) } }
        groups.forEachIndexed { index, group ->
            group.name?.let { name ->
                item(key = "group:$index") {
                    Text(name, Modifier.padding(top = 8.dp), style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.primary)
                }
            }
            items(group.choices, key = { "choice:${it.value}" }) { choice ->
                ChoiceRow(choice, choice.value == option.current, controls.elevates(option.id, choice.value), busy) { pick(choice.value) }
            }
            group.omitted?.let { count -> item(key = "groupHidden:$index") { ControlNote(hiddenNote(count)) } }
        }
        if (groups.isEmpty()) item { ControlNote(NO_MATCHES) }
        if (query.isBlank()) option.omitted?.let { count -> item { ControlNote(hiddenNote(count)) } }
    }
}

@Composable
private fun ChoiceRow(choice: ControlChoice, selected: Boolean, elevated: Boolean, busy: Boolean, onClick: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(16.dp))
            .background(if (selected) colors.secondaryContainer else colors.surfaceContainerHigh)
            .selectable(selected = selected, enabled = !busy && !selected, role = Role.RadioButton, onClick = onClick)
            .padding(horizontal = 14.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Icon(
            if (selected) Icons.Rounded.RadioButtonChecked else Icons.Rounded.RadioButtonUnchecked,
            null,
            Modifier.size(20.dp),
            tint = if (selected) colors.primary else colors.onSurfaceVariant,
        )
        Column(Modifier.weight(1f)) {
            Text(choice.name, style = MaterialTheme.typography.bodyLarge, color = if (busy) colors.onSurfaceVariant else colors.onSurface)
            choice.description?.let { ControlNote(it) }
        }
        if (elevated) ElevatedMark()
    }
}

@Composable
private fun ElevatedMark() {
    val colors = MaterialTheme.colorScheme
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
        Icon(Icons.Rounded.Warning, null, Modifier.size(16.dp), tint = colors.error)
        Text(ELEVATED_LABEL, style = MaterialTheme.typography.labelMedium, color = colors.error)
    }
}

@Composable
private fun ControlNote(text: String) {
    Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
}
