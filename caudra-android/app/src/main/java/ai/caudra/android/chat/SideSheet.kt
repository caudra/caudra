package ai.caudra.android.chat

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.ChatBubbleOutline
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Badge
import androidx.compose.material3.BadgedBox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

private const val SIDE_TITLE = "Side question"
private const val SIDE_HEIGHT = 0.9f
private const val SIDE_LINES = 4

@Composable
internal fun SideButton(side: SideConversation) {
    val colors = MaterialTheme.colorScheme
    val status = when {
        side.busy -> "Answering"
        side.unread -> "New answer"
        side.draft.isNotEmpty() -> "Draft"
        else -> null
    }
    IconButton(side::show, Modifier.semantics { if (status != null) stateDescription = status }) {
        BadgedBox(badge = { if (side.unread && !side.busy) Badge(containerColor = colors.primary) }) {
            Box(contentAlignment = Alignment.Center) {
                if (side.busy) CircularProgressIndicator(Modifier.size(32.dp), strokeWidth = 2.dp)
                Icon(Icons.Rounded.ChatBubbleOutline, SIDE_TITLE, Modifier.size(20.dp), tint = colors.primary)
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SideSheet(
    side: SideConversation, state: ChatState, ask: (SideQuestion) -> Boolean, stop: () -> Unit,
    read: suspend (OutputRef) -> List<OutputSection>, reconnect: () -> Unit, insert: (String) -> Boolean,
) {
    val colors = MaterialTheme.colorScheme
    val ready = state.phase == Phase.Ready && side.supported
    val canAsk = ready && !side.busy
    val last = side.exchanges.lastOrNull()
    ModalBottomSheet(onDismissRequest = side::hide, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = colors.background) {
        Column(Modifier.fillMaxWidth().fillMaxHeight(SIDE_HEIGHT).imePadding()) {
            SideHeader(side)
            Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                if (last == null && !side.busy) {
                    Column(Modifier.verticalScroll(rememberScrollState()).padding(28.dp), horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(12.dp)) {
                        Icon(Icons.Rounded.ChatBubbleOutline, null, Modifier.size(32.dp), tint = colors.primary)
                        Text("Ask about this chat without interrupting it. Side questions use read-only tools and stay out of chat history.",
                            style = MaterialTheme.typography.bodyMedium, color = colors.onSurfaceVariant, textAlign = TextAlign.Center)
                        if (side.canCatchUp) TextButton({ ask(SideQuestion("", SideAction.CatchUp)) }, enabled = canAsk) { Text(SIDE_CATCH_UP) }
                    }
                } else SideThread(side, read)
            }
            if (last != null) HorizontalDivider(color = colors.outlineVariant)
            Column(Modifier.padding(horizontal = 16.dp, vertical = 10.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                when {
                    state.phase is Phase.Offline -> TextButton(reconnect) { Text("Reconnect to ask a side question") }
                    state.phase == Phase.Connecting -> Text("Connecting…", style = MaterialTheme.typography.bodySmall)
                    !side.supported -> Text(SIDE_UNSUPPORTED, style = MaterialTheme.typography.bodySmall)
                    state.asks.isNotEmpty() -> TextButton(side::hide) { Text("Review request in chat") }
                    last?.result != null -> TextButton({
                        if (insert(last.result.orEmpty())) {
                            last.used()
                            side.hide()
                        }
                    }, enabled = !state.sending) { Text("Use in chat") }
                    side.canSummarize && canAsk -> TextButton({ ask(SideQuestion("", SideAction.Summarize)) }) { Text(SIDE_SUMMARY) }
                }
                side.error?.let { Notice(it) { side.error = null } }
                Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(28.dp), color = colors.surfaceContainerHigh) {
                    Row(Modifier.padding(start = 12.dp, end = 6.dp, top = 6.dp, bottom = 6.dp), verticalAlignment = Alignment.Bottom) {
                        val hint = if (last == null) "Ask a side question" else "Ask a follow-up"
                        ComposerInput(side.draft, { side.draft = it }, hint, false, Modifier.weight(1f), SIDE_LINES)
                        val active = side.active
                        if (active != null) {
                            FilledTonalIconButton(stop, enabled = !side.sending && side.stopping == null && (active.runId != null || active.from == null)) {
                                Icon(Icons.Rounded.Stop, "Stop side question")
                            }
                        } else FilledIconButton({
                            val text = side.draft.trim()
                            if (ask(sideCommand(text, inSheet = true) ?: SideQuestion(text))) side.draft = ""
                        }, enabled = canAsk && side.draft.isNotBlank()) { Icon(Icons.Rounded.ArrowUpward, "Send side question") }
                    }
                }
            }
        }
    }
}

@Composable
private fun SideHeader(side: SideConversation) {
    var discard by remember { mutableStateOf(false) }
    Row(Modifier.fillMaxWidth().padding(start = 20.dp, end = 8.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(SIDE_TITLE, Modifier.weight(1f), style = MaterialTheme.typography.titleLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
        if (side.canReset && side.exchanges.isNotEmpty()) {
            IconButton(side::reset, enabled = !side.busy) { Icon(Icons.Rounded.Add, "New thread") }
            IconButton({ discard = true }, enabled = !side.busy) { Icon(Icons.Rounded.DeleteOutline, "Forget") }
        }
        IconButton(side::hide) { Icon(Icons.Rounded.Close, "Close side question") }
    }
    if (discard) AlertDialog(onDismissRequest = { discard = false },
        title = { Text("Forget this side conversation?") },
        text = { Text("This clears the questions, answers and draft on this phone only. Your next side question starts a new thread.") },
        dismissButton = { TextButton({ discard = false }) { Text("Cancel") } },
        confirmButton = { TextButton({ side.reset(); side.hide() }, enabled = !side.busy) { Text("Forget", color = MaterialTheme.colorScheme.error) } },
    )
}

@Composable
private fun SideThread(side: SideConversation, read: suspend (OutputRef) -> List<OutputSection>) {
    val latest = side.exchanges.lastOrNull()
    val newest = latest?.let { "${it.id}:${it.entries.lastOrNull()?.key}" }
    val colors = MaterialTheme.colorScheme
    ConversationList(rememberLazyListState(), false, newest, side.busy) {
        if (side.busy) item("working") { Working(side.stopping != null) }
        for (exchange in side.exchanges.asReversed()) {
            val id = exchange.id
            val status = when (exchange.outcome) {
                SideOutcome.Cancelled -> "Stopped"
                SideOutcome.Failed -> exchange.error
                SideOutcome.Interrupted -> "The connection closed before the answer finished."
                else -> null
            }
            if (status != null) item("status:$id") {
                Text(status, style = MaterialTheme.typography.bodyMedium, color = if (exchange.error != null) colors.error else colors.onSurfaceVariant)
            }
            items(exchange.entries.asReversed(), key = { "entry:$id:${it.key}" }, contentType = { it::class }) {
                EntryRow(it, read, false, {}, {}, streaming = exchange.outcome == SideOutcome.Running && it == exchange.entries.lastOrNull())
            }
            item("question:$id") {
                Column(horizontalAlignment = Alignment.End, modifier = Modifier.fillMaxWidth()) {
                    exchange.from?.let { Text("Asked from $it", style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant) }
                    val question = Message(id, Role.User, exchange.question ?: "Asked before you joined")
                    EntryRow(question, read, false, {}, {})
                }
            }
        }
    }
}
