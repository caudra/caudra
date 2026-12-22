package ai.caudra.android.workspace

import ai.caudra.android.ActionLabel
import ai.caudra.android.chat.Markdown
import ai.caudra.android.network.ServerError
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.AccountTree
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.ArrowDownward
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.SwapHoriz
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

internal enum class CardStep { Read, Edit, Move }

internal class CardPanel(val lane: BoardLane, card: BoardCard?) {
    var card by mutableStateOf(card)
        private set
    var conflict by mutableStateOf<BoardCard?>(null)
    var step by mutableStateOf(if (card == null) CardStep.Edit else CardStep.Read)
    var title by mutableStateOf(card?.title.orEmpty())
    var description by mutableStateOf(card?.description.orEmpty())
    var labels by mutableStateOf(card?.labels.orEmpty())
    var label by mutableStateOf("")
    val values get() = (labels + label.trim()).filter { it.isNotBlank() }.distinct()
    val dirty get() = title != card?.title.orEmpty() || description != card?.description.orEmpty() || values != card?.labels.orEmpty()
    var problem by mutableStateOf<String?>(null)

    fun reconcile(latest: BoardCard, keepEdits: Boolean) {
        val base = card ?: return
        if (!keepEdits || title == base.title) title = latest.title
        if (!keepEdits || description == base.description) description = latest.description
        if (!keepEdits || values == base.labels) {
            labels = latest.labels
            label = ""
        }
        card = latest
        conflict = null
    }
}

private fun problem(error: Exception) = when {
    error.message == CARD_GONE || error.message == CARD_CHANGED -> error.message
    error is ServerError && error.status == 409 -> "This card changed elsewhere. Copy any edits you want to keep, then refresh the board."
    error is ServerError && error.status == 404 -> "The card or lane is no longer available. Refresh the board."
    error is ServerError && error.status == 403 -> "You don’t have permission to change this board."
    error is ServerError && error.status == 413 -> "This card is too large to save. Shorten the description."
    else -> "Couldn’t confirm the change. Refresh the board before trying again."
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun CardSheet(
    panel: CardPanel, place: Place, board: QueueBoard, api: QueueApi, launched: (QueueItem) -> Boolean,
    close: () -> Unit, start: (QueueItem, Boolean) -> Unit, updated: (QueueBoard, BoardCard?) -> Unit,
) {
    val card = panel.card
    val lane = panel.lane
    val scope = rememberCoroutineScope()
    var saving by remember { mutableStateOf(false) }
    var deleting by remember { mutableStateOf(false) }
    var discard by remember { mutableStateOf(false) }
    fun dismiss() {
        if (saving) return
        if (panel.dirty) discard = true else close()
    }
    fun submit(change: suspend () -> QueueBoard) {
        if (saving) return
        saving = true
        panel.problem = null
        scope.launch {
            try {
                val next = change()
                val target = if (card != null) next.cards.find { it.id == card.id }
                    else next.inLane(lane.id).lastOrNull { it.title == panel.title.trim() && board.cards.none { old -> old.id == it.id } }
                updated(next, target)
                close()
            } catch (cancelled: CancellationException) {
                panel.problem = "Check the board before trying again. The change may have gone through."
                throw cancelled
            } catch (failure: StaleCard) {
                panel.conflict = failure.latest
            } catch (failure: Exception) {
                panel.problem = problem(failure)
            } finally {
                saving = false
            }
        }
    }
    val sheet = rememberModalBottomSheetState(skipPartiallyExpanded = true, confirmValueChange = {
        it != SheetValue.Hidden || (!saving && !panel.dirty)
    })
    ModalBottomSheet(onDismissRequest = ::dismiss, sheetState = sheet, sheetGesturesEnabled = !saving && !panel.dirty) {
        BackHandler(panel.dirty || saving) { dismiss() }
        Column(Modifier.fillMaxWidth().imePadding().padding(horizontal = 20.dp).padding(bottom = 16.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                val heading = when (panel.step) {
                    CardStep.Read -> lane.name
                    CardStep.Move -> "Move card"
                    CardStep.Edit -> if (card == null) "New card · ${lane.name}" else "Edit card"
                }
                Text(heading, Modifier.weight(1f), style = MaterialTheme.typography.titleLarge, maxLines = 2, overflow = TextOverflow.Ellipsis)
                IconButton(::dismiss, enabled = !saving) { Icon(Icons.Rounded.Close, "Close card") }
            }
            if (saving) LinearProgressIndicator(Modifier.fillMaxWidth())
            panel.problem?.let { Text(it, color = MaterialTheme.colorScheme.error) }
            key(panel.step) {
                Column(Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState()).padding(vertical = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    when {
                        panel.step == CardStep.Edit -> CardFields(panel, !saving)
                        card != null && panel.step == CardStep.Move -> {
                            Text(card.title, maxLines = 2, overflow = TextOverflow.Ellipsis)
                            val rows = board.inLane(lane.id)
                            val position = rows.indexOfFirst { it.id == card.id }
                            if (position >= 0) FlowRow {
                                rows.getOrNull(position - 1)?.let { previous ->
                                    TextButton({ submit { api.move(place, card, lane.id, before = previous.id) } }, enabled = !saving) { ActionLabel(Icons.Rounded.ArrowUpward, "Move up") }
                                }
                                rows.getOrNull(position + 1)?.let { next ->
                                    TextButton({ submit { api.move(place, card, lane.id, after = next.id) } }, enabled = !saving) { ActionLabel(Icons.Rounded.ArrowDownward, "Move down") }
                                }
                            }
                            for (destination in board.lanes) {
                                TextButton({ submit { api.move(place, card, destination.id) } }, Modifier.fillMaxWidth(),
                                    enabled = !saving && destination.id != lane.id) {
                                    Text(destination.name, Modifier.weight(1f))
                                    if (destination.id == lane.id) Text("Current")
                                }
                            }
                        }
                        card != null -> {
                            Text(card.title, style = MaterialTheme.typography.headlineSmall)
                            if (card.labels.isNotEmpty()) Text(card.labels.joinToString(" · "), color = MaterialTheme.colorScheme.primary)
                            FlowRow {
                                TextButton({ panel.step = CardStep.Edit }, enabled = !saving) { ActionLabel(Icons.Rounded.Edit, "Edit") }
                                if (board.lanes.size > 1 || board.inLane(lane.id).size > 1) {
                                    TextButton({ panel.step = CardStep.Move }, enabled = !saving) { ActionLabel(Icons.Rounded.SwapHoriz, "Move") }
                                }
                                TextButton({ deleting = true }, enabled = !saving, colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error)) {
                                    ActionLabel(Icons.Rounded.DeleteOutline, "Delete")
                                }
                            }
                            if (card.description.isNotBlank()) Markdown(card.description)
                        }
                    }
                }
            }
            if (panel.step == CardStep.Edit) {
                Button({ submit { api.save(place, card, lane.id, panel.title, panel.description, panel.values) } }, Modifier.fillMaxWidth(),
                    enabled = !saving && panel.title.isNotBlank() && panel.dirty) {
                    if (card == null) ActionLabel(Icons.Rounded.Add, "Create card") else ActionLabel(Icons.Rounded.Check, "Save changes")
                }
            } else if (panel.step == CardStep.Read && card != null && !lane.done) {
                val item = card.item(place, lane.name)
                if (launched(item)) Text("Session started. Find it in Workspace.")
                else FlowRow {
                    Button({ start(item, false) }, enabled = !saving) { ActionLabel(Icons.Rounded.PlayArrow, "Start session") }
                    if (place.tree != null) TextButton({ start(item, true) }, enabled = !saving) { ActionLabel(Icons.Rounded.AccountTree, "Start in new worktree") }
                }
            }
        }
    }
    panel.conflict?.let { latest ->
        AlertDialog(onDismissRequest = { panel.conflict = null }, title = { Text("Card changed elsewhere") },
            text = { Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text("Here’s the latest version. You can apply your edits to it and review before saving.")
                Text(latest.title, style = MaterialTheme.typography.titleMedium)
                if (latest.labels.isNotEmpty()) Text(latest.labels.joinToString(" · "))
                if (latest.description.isNotBlank()) Text(latest.description)
            } },
            confirmButton = { TextButton({ panel.reconcile(latest, true) }) { Text("Reapply my edits") } },
            dismissButton = { TextButton({ panel.reconcile(latest, false) }) { Text("Use latest") } })
    }
    if (deleting && card != null) AlertDialog(onDismissRequest = { deleting = false },
        title = { Text("Delete card?") },
        text = { Column(Modifier.verticalScroll(rememberScrollState())) {
            Text(card.title, style = MaterialTheme.typography.titleMedium)
            Text("This permanently deletes the card. Linked sessions won’t be deleted.", Modifier.padding(top = 12.dp))
        } },
        confirmButton = { TextButton({ deleting = false; submit { api.delete(place, card) } }) { Text("Delete card", color = MaterialTheme.colorScheme.error) } },
        dismissButton = { TextButton({ deleting = false }) { Text("Cancel") } })
    if (discard) AlertDialog(onDismissRequest = { discard = false }, title = { Text("Discard changes?") },
        confirmButton = { TextButton(close) { Text("Discard") } }, dismissButton = { TextButton({ discard = false }) { Text("Keep editing") } })
}

@Composable
private fun CardFields(panel: CardPanel, enabled: Boolean) {
    OutlinedTextField(panel.title, { panel.title = it }, Modifier.fillMaxWidth(), enabled = enabled, label = { Text("Title") }, singleLine = true)
    OutlinedTextField(panel.description, { panel.description = it }, Modifier.fillMaxWidth(), enabled = enabled,
        label = { Text("Description") }, minLines = 3, maxLines = 10)
    if (panel.labels.isNotEmpty()) FlowRow {
        for (label in panel.labels) TextButton({ panel.labels -= label }, enabled = enabled) {
            Text(label, Modifier.weight(1f, fill = false))
            Icon(Icons.Rounded.Close, "Remove label $label")
        }
    }
    OutlinedTextField(panel.label, { panel.label = it }, Modifier.fillMaxWidth(), enabled = enabled, label = { Text("Label") }, singleLine = true,
        trailingIcon = { TextButton({ panel.labels = panel.values; panel.label = "" }, enabled = enabled && panel.label.isNotBlank()) { Text("Add") } })
}
