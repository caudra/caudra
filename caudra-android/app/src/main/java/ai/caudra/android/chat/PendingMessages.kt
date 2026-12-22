package ai.caudra.android.chat

import ai.caudra.android.ActionLabel
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.Send
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun PendingMessages(state: ChatState, controller: ChatController) {
    val held = state.held
    val first = held.first()
    val controls = state.controls
    var expanded by remember { mutableStateOf(false) }
    val status = when {
        first.delivery == Delivery.Uncertain -> "Delivery uncertain"
        first.delivery == Delivery.Rejected -> "Message refused"
        state.phase != Phase.Ready -> "Waiting for a connection"
        !state.attachments.accepts(first.files) -> "Unsupported attachment"
        controls?.elevated != false -> "Check permissions before sending"
        else -> "Queued"
    }
    TextButton({ controller.manage(true); expanded = true }, Modifier.fillMaxWidth()) {
        Text("$status · Manage (${held.size})", maxLines = 2, overflow = TextOverflow.Ellipsis)
    }
    if (!expanded) return
    DisposableEffect(controller) { onDispose { controller.manage(false) } }
    ModalBottomSheet(onDismissRequest = { expanded = false }) {
        LazyColumn(Modifier.fillMaxWidth().padding(horizontal = 24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            item {
                Text(status, style = MaterialTheme.typography.titleLarge)
                Text("Sending pauses while you review this list. Close it to resume. Edit moves a message back to your draft.", Modifier.padding(vertical = 8.dp))
            }
            items(held, key = { it.messageId }) { entry ->
                val files = remember(entry.files) { entry.files.map { it.sentFile() } }
                Column {
                    if (entry.text.isNotEmpty()) Text(entry.text, maxLines = 6, overflow = TextOverflow.Ellipsis)
                    if (files.isNotEmpty()) SentFiles(files)
                    val supported = state.attachments.accepts(entry.files)
                    if (state.phase == Phase.Ready && !supported) Text(UNSUPPORTED_ATTACHMENT, color = MaterialTheme.colorScheme.error)
                    if (entry.delivery == Delivery.Uncertain) {
                        Text("This may have reached the agent. Removing it here won’t stop work already started.", color = MaterialTheme.colorScheme.error)
                    }
                    FlowRow {
                        TextButton({ controller.takeBack(entry, true); expanded = false }) { ActionLabel(Icons.Rounded.Edit, "Edit") }
                        TextButton({ controller.takeBack(entry, false) }) { ActionLabel(Icons.Rounded.DeleteOutline, "Remove") }
                        if (supported && entry == state.pending.first() && state.canSend && controls != null && state.inFlight == null) {
                            var confirm by remember(controls, entry) { mutableStateOf(false) }
                            TextButton({ confirm = true }) { ActionLabel(Icons.AutoMirrored.Rounded.Send, "Review and send") }
                            if (confirm) AlertDialog(onDismissRequest = { confirm = false },
                                title = { Text(if (entry.delivery == Delivery.Uncertain) "Send again?" else "Send message?") },
                                text = {
                                    Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                                        Text(controls.summary)
                                        if (entry.delivery == Delivery.Uncertain && !state.retrySafe) {
                                            Text("The agent could run the same request twice. Check the conversation first.", color = MaterialTheme.colorScheme.error)
                                        }
                                        if (entry.text.isNotEmpty()) Text(entry.text)
                                        if (files.isNotEmpty()) SentFiles(files)
                                    }
                                },
                                confirmButton = { TextButton({ controller.resend(entry, controls); expanded = false }) { Text("Send") } },
                                dismissButton = { TextButton({ confirm = false }) { Text("Cancel") } })
                        }
                    }
                }
            }
        }
    }
}
