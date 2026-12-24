package ai.caudra.android.chat

import ai.caudra.android.ActionLabel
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
import androidx.compose.material.icons.rounded.AutoAwesome
import androidx.compose.material.icons.rounded.ChatBubbleOutline
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Badge
import androidx.compose.material3.BadgedBox
import androidx.compose.material3.Button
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
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import org.json.JSONObject

private const val SIDE_TITLE = "Side question"
private const val SIDE_HEIGHT = 0.9f
private const val SIDE_LINES = 4

@Composable
internal fun SideButton(side: SideConversation, form: SideForm? = null) {
    val colors = MaterialTheme.colorScheme
    val status = when {
        side.busy -> "Answering"
        side.unread -> "New answer"
        side.draft.isNotEmpty() -> "Draft"
        else -> null
    }
    IconButton({ side.show(form) }, Modifier.semantics { if (status != null) stateDescription = status }) {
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
    read: suspend (OutputRef) -> List<OutputSection>, reconnect: () -> Unit, insert: ((String) -> Boolean)? = null, apply: (() -> Unit)? = null,
    planWaits: Boolean = false,
) {
    val colors = MaterialTheme.colorScheme
    val ready = state.phase == Phase.Ready && side.supported
    val canAsk = ready && !side.busy
    val form = side.about
    val plan = side.aboutPlan && planWaits
    val exchanges = side.visible
    val last = exchanges.lastOrNull()
    val field = remember { FocusRequester() }
    val keyboard = LocalSoftwareKeyboardController.current
    ModalBottomSheet(onDismissRequest = side::hide, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = colors.background) {
        Column(Modifier.fillMaxWidth().fillMaxHeight(SIDE_HEIGHT).imePadding()) {
            SideHeader(side) {
                side.reset()
                field.requestFocus()
                keyboard?.show()
            }
            Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                if (last == null && !side.busy) {
                    Column(Modifier.verticalScroll(rememberScrollState()).padding(28.dp), horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(12.dp)) {
                        Icon(Icons.Rounded.ChatBubbleOutline, null, Modifier.size(32.dp), tint = colors.primary)
                        Text(when {
                            plan -> "Ask about the finished plan. It keeps waiting for your choice. Side questions use read-only tools and stay out of chat history."
                            form == null -> "Ask about this chat without interrupting it. Side questions use read-only tools and stay out of chat history."
                            else -> "Ask about the questions and choices on this form. Your draft answers stay on this phone, and nothing is sent to the agent until you send the form."
                        },
                            style = MaterialTheme.typography.bodyMedium, color = colors.onSurfaceVariant, textAlign = TextAlign.Center)
                        if (side.canCatchUp) TextButton({ ask(SideQuestion("", SideAction.CatchUp)) }, enabled = canAsk) { Text(SIDE_CATCH_UP) }
                    }
                } else SideThread(side, exchanges, read)
            }
            if (last != null) HorizontalDivider(color = colors.outlineVariant)
            Column(Modifier.padding(horizontal = 16.dp, vertical = 10.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                when {
                    state.phase is Phase.Offline -> TextButton(reconnect) { Text("Reconnect to ask a side question") }
                    state.phase == Phase.Connecting -> Text("Connecting…", style = MaterialTheme.typography.bodySmall)
                    !side.supported -> Text(SIDE_UNSUPPORTED, style = MaterialTheme.typography.bodySmall)
                    form != null -> if (side.canSuggest && canAsk) {
                        if (apply != null && side.suggested(form)) Button(apply) { ActionLabel(Icons.Rounded.Check, "Apply to form") }
                        else TextButton({ ask(SideQuestion("", SideAction.Suggest, form)) }) { ActionLabel(Icons.Rounded.AutoAwesome, SUGGEST) }
                    }
                    state.asks.isNotEmpty() -> TextButton(side::hide) { Text("Review request in chat") }
                    last?.result != null && insert != null -> TextButton({
                        if (insert(last.result.orEmpty())) {
                            last.used()
                            side.hide()
                        }
                    }, enabled = !state.sending) { Text("Use in chat") }
                    side.canSummarize && canAsk && plan -> TextButton({ ask(SideQuestion("", SideAction.RefinePlan)) }) { ActionLabel(Icons.Rounded.Edit, REFINE_PLAN) }
                    side.canSummarize && canAsk -> TextButton({ ask(SideQuestion("", SideAction.Summarize)) }) { Text(SIDE_SUMMARY) }
                }
                side.error?.let { Notice(it) { side.error = null } }
                Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(28.dp), color = colors.surfaceContainerHigh) {
                    Row(Modifier.padding(start = 12.dp, end = 6.dp, top = 6.dp, bottom = 6.dp), verticalAlignment = Alignment.Bottom) {
                        val hint = when {
                            last != null -> "Ask a follow-up"
                            form != null -> "Ask about this form"
                            plan -> "Ask about the plan"
                            else -> "Ask a side question"
                        }
                        ComposerInput(side.draft, { side.draft = it }, hint, false, Modifier.weight(1f), SIDE_LINES, Modifier.focusRequester(field))
                        val active = side.active
                        if (active != null) {
                            FilledTonalIconButton(stop, enabled = !side.sending && side.stopping == null && (active.runId != null || active.from == null)) {
                                Icon(Icons.Rounded.Stop, "Stop side question")
                            }
                        } else FilledIconButton({
                            val text = side.draft.trim()
                            val parsed = sideCommand(text, inSheet = true) ?: SideQuestion(text)
                            val action = when {
                                parsed.action != SideAction.Summarize -> parsed.action
                                form != null -> SideAction.Suggest
                                plan -> SideAction.RefinePlan
                                else -> parsed.action
                            }
                            if (ask(parsed.copy(action = action, form = form))) side.draft = ""
                        }, enabled = canAsk && side.draft.isNotBlank()) { Icon(Icons.Rounded.ArrowUpward, "Send side question") }
                    }
                }
            }
        }
    }
}

@Composable
private fun SideHeader(side: SideConversation, newThread: () -> Unit) {
    var discard by remember { mutableStateOf(false) }
    Row(Modifier.fillMaxWidth().padding(start = 20.dp, end = 8.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(if (side.about == null) SIDE_TITLE else "About this form", Modifier.weight(1f), style = MaterialTheme.typography.titleLarge,
            maxLines = 1, overflow = TextOverflow.Ellipsis)
        if (side.canReset && side.exchanges.isNotEmpty()) {
            IconButton(newThread, enabled = !side.busy) { Icon(Icons.Rounded.Add, "New thread") }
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
private fun SideThread(side: SideConversation, exchanges: List<SideExchange>, read: suspend (OutputRef) -> List<OutputSection>) {
    val latest = exchanges.lastOrNull()
    val newest = latest?.let { "${it.id}:${it.entries.lastOrNull()?.key}" }
    val start = rememberStreamStart(newest, latest?.entries?.size ?: 0, side.busy)
    val colors = MaterialTheme.colorScheme
    ConversationList(rememberLazyListState(), side.busy, working = { Working(side.stopping != null, side.active?.prefill, side.active?.wait) }) {
        for (exchange in exchanges.asReversed()) {
            val id = exchange.id
            val status = when (exchange.outcome) {
                SideOutcome.Cancelled -> "Stopped"
                SideOutcome.Failed -> exchange.error
                SideOutcome.Interrupted -> "The connection closed before the answer finished."
                else -> if (exchange.missingSuggestion) "The answer didn’t match the form. You can still copy it." else null
            }
            if (status != null) item("status:$id") {
                Text(status, style = MaterialTheme.typography.bodyMedium, color = if (exchange.error != null) colors.error else colors.onSurfaceVariant)
            }
            exchange.preview?.let { suggestion ->
                item("suggestion:$id") { SuggestionCard(suggestion, side.about) }
            }
            items(exchange.visibleEntries.asReversed(), key = { "entry:$id:${it.key}" }, contentType = { it::class }) {
                val streaming = exchange.outcome == SideOutcome.Running && it == exchange.entries.lastOrNull()
                EntryRow(it, read, false, {}, {}, streaming = streaming, start = if (streaming && exchange === latest) start else null)
            }
            item("question:$id") {
                Column(horizontalAlignment = Alignment.End, modifier = Modifier.fillMaxWidth()) {
                    if (side.about == null && exchange.clarifying) Text("About a question form", style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant)
                    exchange.from?.let { Text("Asked from $it", style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant) }
                    val question = Message(id, Role.User, exchange.question ?: "Asked before you joined")
                    EntryRow(question, read, false, {}, {})
                }
            }
        }
    }
}

@Composable
private fun SuggestionCard(suggestion: JSONObject, form: SideForm?) {
    val colors = MaterialTheme.colorScheme
    Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(16.dp), color = colors.surfaceContainerLow) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            for (answer in suggestion.objects("answers")) {
                val number = answer.optInt("question")
                val question = form?.ask?.questions?.getOrNull(number - 1)
                Text(question?.header?.ifBlank { question.text } ?: "Question $number", style = MaterialTheme.typography.labelLarge, color = colors.primary)
                for (label in answer.strings("pick")) {
                    val description = question?.choices?.find { it.label == label }?.description
                    Text(visible(if (description.isNullOrBlank()) label else "$label · $description"), style = MaterialTheme.typography.titleMedium)
                }
                answer.text("custom")?.takeIf(String::isNotBlank)?.let { Text(visible(it)) }
                answer.text("why")?.takeIf(String::isNotBlank)?.let {
                    Text(previewText(it), style = MaterialTheme.typography.bodyMedium, color = colors.onSurfaceVariant)
                }
            }
        }
    }
}
