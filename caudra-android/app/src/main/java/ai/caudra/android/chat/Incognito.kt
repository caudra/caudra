package ai.caudra.android.chat

import android.os.Build
import android.view.WindowManager.LayoutParams.FLAG_SECURE
import android.view.inputmethod.EditorInfo
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.LocalSaveableStateRegistry
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.InterceptPlatformTextInput
import androidx.compose.ui.platform.PlatformTextInputInterceptor
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.flow.first

private const val DISCLOSURE = "Read-only. Caudra records usage and your provider receives the messages. This chat stays in memory until you discard it, switch hubs or the app closes."

private const val CONTROLS_NOTE = "Model and effort apply to your next question. Permissions change right away. This device remembers these choices, not the chat."

@OptIn(ExperimentalComposeUiApi::class)
@Composable
internal fun Incognito(chat: PrivateChat, hide: (Boolean) -> Unit) {
    val window = requireNotNull(LocalActivity.current).window
    DisposableEffect(window) {
        val secured = window.attributes.flags and FLAG_SECURE != 0
        window.addFlags(FLAG_SECURE)
        onDispose { if (!secured) window.clearFlags(FLAG_SECURE) }
    }
    val interceptor = remember {
        PlatformTextInputInterceptor { request, next ->
            next.startInputMethod { info ->
                request.createInputConnection(info).also {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                        info.imeOptions = info.imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
                    }
                }
            }
        }
    }
    CompositionLocalProvider(LocalSaveableStateRegistry provides null, LocalPrivateChat provides true) {
        InterceptPlatformTextInput(interceptor) { PrivateConversation(chat, hide) }
    }
}

@Composable
private fun PrivateConversation(chat: PrivateChat, hide: (Boolean) -> Unit) {
    val state by chat.state.collectAsStateWithLifecycle()
    var discard by remember { mutableStateOf(false) }
    var settings by remember { mutableStateOf(false) }
    val list = rememberLazyListState()
    val field = remember { FocusRequester() }
    val ask = state.permissions.firstOrNull()
    val back = { hide(state.turns.isEmpty() && state.draft.isEmpty()) }
    BackHandler(onBack = back)
    Surface(Modifier.fillMaxSize()) {
        Column(Modifier.safeDrawingPadding().imePadding(), horizontalAlignment = Alignment.CenterHorizontally) {
            Row(Modifier.fillMaxWidth().padding(6.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(back) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
                Column(Modifier.weight(1f)) {
                    Text("Incognito", style = MaterialTheme.typography.titleLarge)
                    Text(chat.place.context, style = MaterialTheme.typography.bodySmall, maxLines = 2, overflow = TextOverflow.Ellipsis)
                }
                IconButton({ discard = true }) { Icon(Icons.Rounded.DeleteOutline, "Discard chat") }
            }
            state.controls?.let { controls ->
                ControlsButton(controls, controls.startSummary, { settings = true }, Modifier.align(Alignment.Start).padding(horizontal = 12.dp))
                if (settings) ControlsSheet(controls, CONTROLS_NOTE, { true }, false, null, { settings = false }, chat::configure)
            }
            if (ask != null) {
                PrivateReview(ask, chat.place.root, chat::stop) { allow, seen -> chat.decide(ask, allow, seen) }
            } else {
                Box(Modifier.weight(1f).widthIn(max = 760.dp)) { PrivateThread(state, list) }
                state.error?.let { Text(it, Modifier.padding(horizontal = 16.dp), color = MaterialTheme.colorScheme.error) }
                Row(Modifier.widthIn(max = 760.dp).fillMaxWidth().padding(16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically) {
                    if (state.turns.isEmpty()) TypeAtOnce(field)
                    OutlinedTextField(state.draft, chat::draft, Modifier.weight(1f).focusRequester(field), maxLines = 5,
                        keyboardOptions = KeyboardOptions(autoCorrectEnabled = false),
                        label = { Text("Ask in incognito") }, shape = RoundedCornerShape(20.dp))
                    if (state.running) FilledIconButton(chat::stop) { Icon(Icons.Rounded.Stop, "Stop") }
                    else FilledIconButton({ chat.send(); list.requestScrollToItem(0) }, enabled = state.draft.isNotBlank()) { Icon(Icons.Rounded.ArrowUpward, "Send") }
                }
            }
        }
    }
    if (discard) AlertDialog(onDismissRequest = { discard = false }, title = { Text("Discard incognito chat?") },
        text = { Text("This removes the conversation and draft from this phone. You can’t undo it.") },
        confirmButton = { TextButton({ hide(true) }) { Text("Discard") } },
        dismissButton = { TextButton({ discard = false }) { Text("Cancel") } })
}

@Composable
private fun PrivateThread(state: PrivateState, list: LazyListState) {
    val colors = MaterialTheme.colorScheme
    val latest = state.turns.lastOrNull()
    val newest = latest?.let { "${state.turns.size}:${it.entries.lastOrNull()?.key}" }
    val start = rememberStreamStart(newest, latest?.entries?.size ?: 0, state.running)
    ConversationList(list, state.running, working = { Working(false, state.prefill, state.wait) }) {
        for ((index, turn) in state.turns.withIndex().reversed()) {
            turn.error?.let { item("status:$index") { Text(it, style = MaterialTheme.typography.bodyMedium, color = if (turn.stopped) colors.onSurfaceVariant else colors.error) } }
            items(turn.entries.asReversed(), key = { "$index:${it.key}" }, contentType = { it::class }) {
                val streaming = state.running && turn === latest && it === turn.entries.last()
                PrivateRow(it, streaming, if (streaming) start else null)
            }
            item("question:$index", contentType = Message::class) { PrivateRow(Message("question:$index", Role.User, turn.question)) }
        }
        item("disclosure") { Text(DISCLOSURE, Modifier.padding(vertical = 12.dp), color = colors.onSurfaceVariant) }
    }
}

@Composable
private fun PrivateRow(entry: Entry, streaming: Boolean = false, start: StreamStart? = null) =
    EntryRow(entry, { error("Incognito outputs arrive whole") }, false, {}, {}, streaming = streaming, start = start)

@Composable
internal fun PrivateReview(ask: PrivatePermission, root: String, stop: () -> Unit, decide: (Boolean, Boolean) -> Unit) = key(ask) {
    val readable = ask.readable && safeText(root) && root.isNotBlank()
    val scroll = remember { ScrollState(0) }
    var seen by remember { mutableStateOf(false) }
    LaunchedEffect(scroll) {
        snapshotFlow { scroll.viewportSize > 0 && scroll.maxValue != Int.MAX_VALUE && scroll.value == scroll.maxValue }.first { it }
        seen = true
    }
    Column(Modifier.widthIn(max = 760.dp).fillMaxSize().padding(16.dp)) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            TextButton({ decide(false, seen) }) { Text("Deny") }
            TextButton(stop) { Text("Stop reply") }
        }
        Column(Modifier.weight(1f).fillMaxWidth().verticalScroll(scroll), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("Review request", style = MaterialTheme.typography.headlineSmall)
            if (readable) {
                Text(root)
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    ToolIcon(toolIcon(ask.tool, "permission"), ToolTone.Approval)
                    Text(ask.tool, style = MaterialTheme.typography.titleMedium)
                }
                SelectionContainer { Text(ask.detail, fontFamily = FontFamily.Monospace) }
            } else Text("Caudra can’t show this request safely. Deny it or stop the reply.", color = MaterialTheme.colorScheme.error)
        }
        if (readable) Button({ decide(true, seen) }, enabled = seen, modifier = Modifier.fillMaxWidth()) {
            Text(if (seen) "Allow once" else "Scroll to review the full request")
        }
    }
}
