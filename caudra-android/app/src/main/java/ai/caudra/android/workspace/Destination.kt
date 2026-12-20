package ai.caudra.android.workspace

import ai.caudra.android.chat.ChatController
import ai.caudra.android.chat.ChatState
import ai.caudra.android.chat.Phase
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException

private const val LAST_COMMIT = "Last commit in this checkout"

@Composable
internal fun PlaceRow(place: Place, count: Int? = null, select: () -> Unit) {
    Row(Modifier.fillMaxWidth().clickable(onClick = select).padding(vertical = 14.dp), verticalAlignment = Alignment.CenterVertically) {
        Details(place, Modifier.weight(1f))
        if (count != null) Text(count.toString(), Modifier.padding(start = 12.dp), style = MaterialTheme.typography.labelLarge)
    }
}

@Composable
private fun Details(place: Place, modifier: Modifier) {
    Column(modifier, verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(place.title, style = MaterialTheme.typography.titleMedium)
        Text(place.machine, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary)
        Text(place.root, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun Destination(state: ChatState, controller: ChatController) {
    val place = state.place
    val fresh = state.fresh
    var picking by remember { mutableStateOf(false) }
    var editing by remember(place?.key) { mutableStateOf(false) }
    if (state.creatingTree) {
        Text("Creating worktree…")
        return
    }
    if (state.phase == Phase.Connecting && place == null) return
    if (state.source != null) {
        if (place != null) Details(place, Modifier.fillMaxWidth())
        else TextButton(controller::reconnect, enabled = !state.sending) { Text("Refresh checkouts") }
    } else Card({ picking = true }, enabled = !state.sending && state.phase != Phase.Connecting) {
        Row(Modifier.fillMaxWidth().padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
            if (place != null) Details(place, Modifier.weight(1f)) else Text("Choose a checkout", Modifier.weight(1f))
            Icon(Icons.Rounded.ExpandMore, "Change checkout")
        }
    }
    if (picking) ModalBottomSheet(onDismissRequest = { picking = false }) {
        var query by rememberSaveable { mutableStateOf("") }
        Column(Modifier.padding(horizontal = 24.dp).imePadding()) {
            Text("Choose a checkout", style = MaterialTheme.typography.titleLarge)
            OutlinedTextField(query, { query = it }, Modifier.fillMaxWidth().padding(vertical = 12.dp), singleLine = true,
                placeholder = { Text("Search projects, branches or computers") })
            val choices = state.places.filter { it.matches(query) }
            LazyColumn(Modifier.weight(1f, fill = false)) {
                if (choices.isEmpty()) item { Text("No matching checkouts") }
                items(choices, key = { it.key }) { option ->
                    PlaceRow(option) { picking = false; controller.choose(option) }
                }
            }
            TextButton({ picking = false; controller.reconnect() }) { Text("Refresh checkouts") }
        }
    }
    val source = state.source?.item
    if (place?.tree == null || source != null && (!source.card || source.place.key != place.key)) return
    Row(Modifier.fillMaxWidth().toggleable(fresh != null, enabled = state.canSend, role = Role.Switch) {
        controller.worktree(if (it) Fresh() else null)
    }.padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
        Text("New worktree", Modifier.weight(1f), style = MaterialTheme.typography.titleMedium)
        Switch(fresh != null, null, enabled = state.canSend)
    }
    if (fresh == null) return
    Text("Uncommitted changes stay in this checkout.", style = MaterialTheme.typography.bodyMedium)
    TextButton({ editing = true }, enabled = state.canSend) {
        Text("${fresh.branch.ifBlank { "Automatic branch" }} · from ${fresh.base.removePrefix("refs/heads/").ifBlank { place.branch ?: "HEAD" }}")
    }
    if (editing) ModalBottomSheet(onDismissRequest = { editing = false }) {
        var branch by rememberSaveable { mutableStateOf(fresh.branch) }
        var base by rememberSaveable { mutableStateOf(fresh.base) }
        var refs by remember { mutableStateOf<List<String>?>(null) }
        var failed by remember { mutableStateOf(false) }
        LaunchedEffect(place.key) {
            try {
                refs = controller.bases(place)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                failed = true
            }
        }
        Column(Modifier.padding(horizontal = 24.dp).imePadding()) {
            LazyColumn(Modifier.weight(1f, fill = false)) {
                item {
                    Text("Worktree details", style = MaterialTheme.typography.titleLarge)
                    OutlinedTextField(branch, { branch = it }, Modifier.fillMaxWidth().padding(vertical = 16.dp), singleLine = true,
                        label = { Text("Branch name") }, placeholder = { Text("Automatic") },
                        keyboardOptions = KeyboardOptions(autoCorrectEnabled = false))
                    Text("Start from", style = MaterialTheme.typography.titleSmall)
                }
                items(listOf("") + refs.orEmpty()) { ref ->
                    Row(Modifier.fillMaxWidth().selectable(ref == base, role = Role.RadioButton) { base = ref }.padding(vertical = 14.dp),
                        verticalAlignment = Alignment.CenterVertically) {
                        RadioButton(ref == base, null)
                        Text(ref.removePrefix("refs/heads/").ifBlank { LAST_COMMIT }, Modifier.padding(start = 12.dp))
                    }
                }
                if (failed) item { Text("Couldn’t load other branches.") }
            }
            Button({ controller.worktree(Fresh(branch.trim(), base)); editing = false }, Modifier.fillMaxWidth().padding(vertical = 12.dp),
                enabled = base.isEmpty() || base in refs.orEmpty()) { Text("Done") }
        }
    }
}
