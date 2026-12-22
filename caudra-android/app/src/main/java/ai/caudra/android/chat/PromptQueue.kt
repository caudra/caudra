package ai.caudra.android.chat

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.Send
import androidx.compose.material.icons.rounded.ArrowDownward
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.automirrored.rounded.AssistantDirection
import androidx.compose.material.icons.rounded.SkipNext
import androidx.compose.material.icons.rounded.SwapHoriz
import androidx.compose.material.icons.rounded.MoreHoriz
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

private class QueueChoice(val queue: OwnerQueue, val item: WaitingPrompt, val action: QueueAction, val original: String? = null)

private fun QueueAction.icon() = when (this) {
    QueueAction.Edit -> Icons.Rounded.Edit
    QueueAction.Up -> Icons.Rounded.ArrowUpward
    QueueAction.Down -> Icons.Rounded.ArrowDownward
    QueueAction.Guide -> Icons.AutoMirrored.Rounded.AssistantDirection
    QueueAction.Next -> Icons.Rounded.SkipNext
    QueueAction.Replace -> Icons.Rounded.SwapHoriz
    QueueAction.Send -> Icons.AutoMirrored.Rounded.Send
    QueueAction.Delete -> Icons.Rounded.DeleteOutline
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun PromptQueue(queue: OwnerQueue, mode: String?, controller: ChatController) {
    var open by remember { mutableStateOf(false) }
    if (queue.waiting.isNotEmpty()) TextButton({ open = true }) { Text("${queue.waiting.size} queued") }
    if (!open) return
    val scope = rememberCoroutineScope()
    var busy by remember { mutableStateOf(false) }
    var choice by remember { mutableStateOf<QueueChoice?>(null) }
    var problem by remember { mutableStateOf<String?>(null) }
    fun apply(selected: QueueChoice, text: String = "") {
        if (busy) return
        busy = true
        problem = null
        scope.launch {
            problem = controller.changeQueue(selected.queue, selected.item, selected.action, text)
            if (problem == null || selected.original == null) choice = null
            busy = false
        }
    }
    fun select(item: WaitingPrompt, action: QueueAction) {
        if (busy) return
        problem = null
        when (action) {
            QueueAction.Edit -> {
                busy = true
                scope.launch {
                    val original = controller.queuedText(queue, item)
                    if (original == null) problem = "Couldn’t load the full prompt. Check the queue before editing."
                    else choice = QueueChoice(queue, item, action, original)
                    busy = false
                }
            }
            QueueAction.Up, QueueAction.Down -> apply(QueueChoice(queue, item, action))
            else -> choice = QueueChoice(queue, item, action)
        }
    }
    ModalBottomSheet({ open = false }, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        Column(Modifier.fillMaxWidth().padding(horizontal = 20.dp).padding(bottom = 16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("Prompt queue", style = MaterialTheme.typography.titleLarge)
            if (queue.together) Text("Compatible prompts will run together on the next turn.")
            if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
            problem?.let { Text(it, color = MaterialTheme.colorScheme.error) }
            if (queue.waiting.isEmpty()) Text("No prompts waiting.")
            LazyColumn(Modifier.weight(1f, fill = false), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                itemsIndexed(queue.waiting, key = { _, item -> item.id }) { index, item ->
                    if (item.lane.label != queue.waiting.getOrNull(index - 1)?.lane?.label) {
                        Text(item.lane.label, Modifier.padding(bottom = 8.dp), color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.titleMedium)
                    }
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Column(Modifier.weight(1f)) {
                            Text(item.summary, maxLines = 4, overflow = TextOverflow.Ellipsis)
                            val details = listOfNotNull(item.controller, item.mode?.replaceFirstChar(Char::uppercase),
                                "Being edited elsewhere".takeIf { item.editing },
                                "Prompts can’t move past this step".takeIf { item.lane == Lane.Compact })
                            if (details.isNotEmpty()) Text(details.joinToString(" · "), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                        val actions = queue.actions(item, mode)
                        if (actions.isNotEmpty()) Box {
                            var expanded by remember(queue, mode) { mutableStateOf(false) }
                            IconButton({ expanded = true }, enabled = !busy) { Icon(Icons.Rounded.MoreHoriz, "Queued prompt actions") }
                            if (expanded) DropdownMenu(true, { expanded = false }) {
                                actions.forEach { action ->
                                    DropdownMenuItem({ Text(action.label) }, { expanded = false; select(item, action) },
                                        leadingIcon = { Icon(action.icon(), null) })
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    choice?.let { selected ->
        val editing = selected.original != null
        var text by remember(selected) { mutableStateOf(selected.original.orEmpty()) }
        val stale = selected.queue !== queue
        val cancel = { if (!busy) { choice = null; problem = null } }
        val action = selected.action
        AlertDialog(
            onDismissRequest = cancel,
            title = { Text(if (editing) "Edit queued prompt" else "${action.label}?") },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    if (editing) OutlinedTextField(text, { text = it }, label = { Text("Queued prompt") }, readOnly = busy, maxLines = 8)
                    else Text(selected.item.summary)
                    if (action == QueueAction.Replace) Text("This stops the current turn and runs this prompt instead.")
                    if (action == QueueAction.Guide) Text("This sends guidance to the running turn instead of starting a new one.")
                    if (!busy && (stale || problem != null)) Text(problem ?: QUEUE_STALE, color = MaterialTheme.colorScheme.error)
                }
            },
            dismissButton = { TextButton(cancel, enabled = !busy) { Text("Cancel") } },
            confirmButton = {
                Button({ apply(selected, text) }, enabled = !busy && !stale && (!editing || text.isNotBlank() && text != selected.original)) {
                    Text(if (editing) "Save" else action.label)
                }
            },
        )
    }
}
