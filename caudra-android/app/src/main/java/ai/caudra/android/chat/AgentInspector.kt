package ai.caudra.android.chat

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.automirrored.rounded.Send
import androidx.compose.material.icons.rounded.MoreVert
import androidx.compose.material.icons.automirrored.rounded.AltRoute
import androidx.compose.material.icons.rounded.StopCircle
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role as SemanticRole
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

internal val LocalDelegations = compositionLocalOf<Delegations?> { null }
private const val GUIDANCE_LINES = 4
private const val GUIDE = "Send guidance"
private const val REDIRECT = "Interrupt and redirect"
private const val STOP_AGENT = "Stop agent"

internal class Delegations(children: List<Child>, parent: String?, val open: (Child) -> Unit) {
    private val byCall = children.filter { it.parentSessionId == parent && it.parentToolCallId != null }.groupBy { it.parentToolCallId }
    operator fun get(path: String): Child? = byCall[path]?.singleOrNull()
}

internal fun Child.siblings(children: List<Child>, entries: List<Entry>): List<Child> {
    val peers = children.filter { it.parentSessionId == parentSessionId && it.parentPromptId == parentPromptId }
    if (parentPromptId != null) return peers.sortedBy { it.startedAt ?: Long.MAX_VALUE }
    val order = mutableMapOf<String, Int>()
    val turns = mutableMapOf<String, String>()
    var turn: String? = null
    entries.forEachIndexed { index, entry ->
        when (entry) {
            is Message -> if (entry.role == Role.User) turn = entry.key
            is Compaction -> turn = null
            is Notices -> Unit
            is ToolCall -> turn?.let {
                val call = entry.key.removePrefix(TOOL_KEY_PREFIX)
                order[call] = index
                turns[call] = it
            }
        }
    }
    fun Child.call(): String? {
        var call = parentToolCallId ?: return null
        while (call !in turns) {
            if (call.substringAfterLast(':', "").toIntOrNull() == null) return null
            call = call.substringBeforeLast(':')
        }
        return call
    }
    val prompt = turns[call()] ?: return listOf(this)
    return peers.filter { turns[it.call()] == prompt }.sortedWith(compareBy({ order[it.call()] }, { it.parentToolCallId }))
}

internal class AgentInspection(child: Child, list: LazyListState) {
    val ref = child.ref
    private val anchor = list.layoutInfo.visibleItemsInfo.firstOrNull { it.index > 0 }

    fun restore(list: LazyListState, entries: List<Entry>) {
        val row = anchor ?: return
        if (list.canScrollBackward && list.layoutInfo.visibleItemsInfo.any { it.key == row.key && it.size > row.size }) return
        val index = entries.indexOfFirst { it.key == row.key }
        if (index >= 0) list.requestScrollToItem(entries.size - index, -row.offset)
    }
}

private val Child.status: String get() = when (state) {
    ChildState.Working -> when {
        stopping -> "Stopping"
        background -> "Working in the background"
        else -> "Working"
    }
    ChildState.Completed -> "Finished"
    ChildState.Blocked -> "Blocked"
    ChildState.Failed -> "Failed"
    ChildState.Stopped -> "Stopped"
    ChildState.Unknown -> "Status unavailable"
}

@Composable
internal fun AgentCard(agent: Child) {
    val actions = LocalDelegations.current ?: return
    val tone = when (agent.state) {
        ChildState.Working -> ToolTone.Running
        ChildState.Completed -> ToolTone.Done
        ChildState.Blocked, ChildState.Unknown -> ToolTone.Warning
        ChildState.Failed -> ToolTone.Failed
        ChildState.Stopped -> ToolTone.Cancelled
    }
    Row(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp))
            .semantics { stateDescription = agent.status }
            .clickable(role = SemanticRole.Button, onClickLabel = "Inspect agent") { actions.open(agent) }
            .heightIn(min = 48.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        ToolIcon(toolIcon("task"), tone)
        Text(agent.label, Modifier.weight(1f), style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
        if (tone == ToolTone.Warning || tone == ToolTone.Failed) Text(agent.status, style = MaterialTheme.typography.labelSmall, color = warningColor())
        Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
internal fun AgentInspector(
    opened: AgentInspection, children: List<Child>, state: ChatState, controller: ChatController, back: () -> Unit,
) {
    val work = controller.children
    val first = children.find { it.ref == opened.ref }
    if (first == null || state.phase != Phase.Ready) {
        LaunchedEffect(opened) { back() }
        return
    }
    val delegator = children.find { it.sessionId == first.parentSessionId }
    val parent = if (first.parentSessionId == state.sessionId) state.entries else delegator?.entries.orEmpty()
    val pages = remember(first, children, parent) { first.siblings(children, parent) }
    val pager = rememberPagerState(initialPage = pages.indexOf(first)) { pages.size }
    val page = pager.settledPage.coerceIn(pages.indices)
    val agent = pages[page]
    val scope = rememberCoroutineScope()
    val drafts = remember { mutableStateMapOf<ChildRef, String>() }
    val notices = remember { mutableStateMapOf<ChildRef, String>() }
    DisposableEffect(work, agent.ref) {
        work.open(agent.id)
        onDispose { work.close(agent.id) }
    }
    fun send(action: ChildAction) {
        if (pager.isScrollInProgress || action.ref != agent.ref || controller.state.value.asks.isNotEmpty()) return
        scope.launch {
            notices.remove(action.ref)
            notices[action.ref] = when (val outcome = work.perform(action)) {
                is ChildOutcome.Done -> {
                    if (action is ChildAction.Guide && action.text == drafts[action.ref] ||
                        action is ChildAction.Redirect && action.text == drafts[action.ref]) drafts.remove(action.ref)
                    outcome.message
                }
                is ChildOutcome.Refused -> outcome.reason
                ChildOutcome.Lost -> "No confirmation received. Check the conversation before trying again."
            }
        }
    }
    FullScreenDialog(back) {
        val focus = LocalFocusManager.current
        LaunchedEffect(agent.ref) { focus.clearFocus() }
        Column(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing).imePadding(), horizontalAlignment = Alignment.CenterHorizontally) {
            Row(Modifier.widthIn(max = MAX_CONTENT_WIDTH).fillMaxWidth().padding(horizontal = 4.dp, vertical = 6.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(back) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back to conversation") }
                Column(Modifier.weight(1f)) {
                    Text(agent.label, style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    val status = if (pages.size > 1) "${page + 1} of ${pages.size} · ${agent.status}" else agent.status
                    Text(status, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                if (pages.size > 1) {
                    IconButton({ scope.launch { pager.animateScrollToPage(page - 1) } }, enabled = page > 0) {
                        Icon(Icons.AutoMirrored.Rounded.KeyboardArrowLeft, "Previous agent")
                    }
                    IconButton({ scope.launch { pager.animateScrollToPage(page + 1) } }, enabled = page < pages.lastIndex) {
                        Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, "Next agent")
                    }
                }
                if (state.asks.isEmpty() && (agent.canGuide || agent.canStop)) key(agent.ref) {
                    AgentMenu(agent, drafts[agent.ref].orEmpty(), ::send)
                }
            }
            HorizontalPager(pager, Modifier.weight(1f).fillMaxWidth(), key = { pages[it].id }) { index ->
                val child = pages[index]
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    key(child.ref) {
                        val call = parent.find { it.key == TOOL_KEY_PREFIX + child.parentToolCallId } as? ToolCall
                        AgentConversation(child, children, state, controller, delegator, call)
                    }
                }
            }
            Column(Modifier.widthIn(max = MAX_CONTENT_WIDTH).fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp)) {
                notices[agent.ref]?.takeIf { agent.state == ChildState.Working && !agent.stopping && (it != GUIDANCE_SENT || agent.queuedGuidance.isEmpty()) }?.let { notice ->
                    Text(notice, Modifier.padding(bottom = 6.dp).semantics { liveRegion = LiveRegionMode.Polite }, style = MaterialTheme.typography.bodySmall)
                }
                if (state.asks.isNotEmpty()) TextButton(back) { Text("Review request in chat") }
                else if (agent.canGuide || agent.pending != null) key(agent.ref) {
                    val text = drafts[agent.ref].orEmpty()
                    Surface(shape = RoundedCornerShape(24.dp), color = MaterialTheme.colorScheme.surfaceContainer) {
                        Row(Modifier.fillMaxWidth().padding(horizontal = 6.dp), verticalAlignment = Alignment.CenterVertically) {
                            ComposerInput(text, { drafts[agent.ref] = it }, "Guide this agent", !agent.canGuide, Modifier.weight(1f), GUIDANCE_LINES)
                            FilledIconButton({ send(ChildAction.Guide(agent.ref, text)) }, enabled = agent.canGuide && text.isNotBlank() && !pager.isScrollInProgress) {
                                if (agent.pending != null) CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                                else Icon(Icons.AutoMirrored.Rounded.Send, GUIDE)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun AgentMenu(agent: Child, draft: String, send: (ChildAction) -> Unit) {
    var expanded by remember { mutableStateOf(false) }
    var stop by remember { mutableStateOf(false) }
    var redirect by remember { mutableStateOf<String?>(null) }
    Box {
        IconButton({ expanded = true }) { Icon(Icons.Rounded.MoreVert, "Agent actions") }
        DropdownMenu(expanded, { expanded = false }) {
            if (agent.canGuide) DropdownMenuItem({ Text(REDIRECT) }, { expanded = false; redirect = draft },
                leadingIcon = { Icon(Icons.AutoMirrored.Rounded.AltRoute, null) })
            if (agent.canStop) DropdownMenuItem({ Text(STOP_AGENT, color = MaterialTheme.colorScheme.error) }, { expanded = false; stop = true },
                leadingIcon = { Icon(Icons.Rounded.StopCircle, null, tint = MaterialTheme.colorScheme.error) })
        }
    }
    if (stop) AlertDialog(
        onDismissRequest = { stop = false }, title = { Text("Stop this agent?") },
        text = { Text("${agent.label} will stop working. This won’t undo changes it already made.") },
        confirmButton = { TextButton({ stop = false; send(ChildAction.Stop(agent.ref)) }, enabled = agent.canStop) { Text(STOP_AGENT, color = MaterialTheme.colorScheme.error) } },
        dismissButton = { TextButton({ stop = false }) { Text("Cancel") } },
    )
    redirect?.let { replacement ->
        AlertDialog(
            onDismissRequest = { redirect = null }, title = { Text("Interrupt this agent?") },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text("${agent.label} will stop its current turn and start a new one with these instructions.")
                    Surface(shape = RoundedCornerShape(16.dp), color = MaterialTheme.colorScheme.surfaceContainerHighest) {
                        ComposerInput(replacement, { redirect = it }, "New instructions", false, Modifier.fillMaxWidth(), GUIDANCE_LINES)
                    }
                }
            },
            confirmButton = { TextButton({ redirect = null; send(ChildAction.Redirect(agent.ref, replacement)) }, enabled = agent.canGuide && replacement.isNotBlank()) { Text(REDIRECT) } },
            dismissButton = { TextButton({ redirect = null }) { Text("Cancel") } },
        )
    }
}

@Composable
private fun AgentConversation(
    agent: Child, children: List<Child>, state: ChatState, controller: ChatController, delegator: Child?, call: ToolCall?,
) {
    val list = rememberLazyListState()
    val work = controller.children
    val entries = agent.entries
    val newest = entries.lastOrNull()
    val reply = entries.lastOrNull { it !is Notices } as? Message
    val running = agent.state == ChildState.Working
    val actions = waitActions(state, controller, agent.ref.taskId)
    val start = rememberStreamStart(newest?.key, entries.size, running)
    var nested by remember { mutableStateOf<AgentInspection?>(null) }
    nested?.let { opened -> AgentInspector(opened, children, state, controller) { opened.restore(list, entries); nested = null } }
    val links = remember(children, agent.ref) { Delegations(children, agent.sessionId) { nested = AgentInspection(it, list) } }
    val answer = agent.result?.takeUnless { it == agent.error || reply?.role == Role.Agent && reply.text.trim().startsWith(it.trim()) }
    Box(Modifier.widthIn(max = MAX_CONTENT_WIDTH).fillMaxSize()) {
        CompositionLocalProvider(LocalDelegations provides links) {
            ConversationList(list, running, working = {
                val activity = agent.activity
                val prefill = lastingPrefill(agent.prefill)
                val waiting = waitWords(agent.wait) != null
                if (activity.isNullOrBlank() || agent.stopping || prefill != null || waiting) Working(agent.stopping, prefill, agent.wait, actions)
                else Text(activity.replaceFirstChar(Char::uppercase), style = MaterialTheme.typography.bodyMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }) {
                agent.error?.let { item("failure") { Text(it, color = MaterialTheme.colorScheme.error) } }
                if (call?.deferred != null) item("output") {
                    OutputReader(call.summary().headline, call.deferred) { controller.output(it, delegator) }
                } else if (answer != null) item("result") { Markdown(answer) }
                if (agent.queuedGuidance.isNotEmpty()) item("guidance") {
                    Column {
                        Text("Waiting for the agent to read", style = MaterialTheme.typography.labelMedium)
                        agent.queuedGuidance.forEach { Text(it, maxLines = 3, overflow = TextOverflow.Ellipsis) }
                    }
                }
                if (agent.reports.isNotEmpty()) item("reports") {
                    Column {
                        Text("Reports", style = MaterialTheme.typography.labelMedium)
                        agent.reports.forEach { Markdown(it) }
                    }
                }
                items(entries.asReversed(), key = { it.key }, contentType = { it::class }) { entry ->
                    val streaming = running && entry === newest
                    EntryRow(entry, { controller.output(it, agent) }, false, {}, {}, streaming, if (streaming) start else null, inPager = true)
                }
                when {
                    agent.shown == ChildShown.Loading -> item("history") { CircularProgressIndicator(Modifier.size(24.dp)) }
                    agent.shown == ChildShown.Failed -> item("history") { TextButton({ work.retry(agent.id) }) { Text("Retry loading conversation") } }
                    agent.hasEarlier -> item("history") { TextButton({ work.earlier(agent.id) }) { Text("Load earlier messages") } }
                    entries.isEmpty() && !running && answer == null && agent.error == null && call?.deferred == null -> item("history") {
                        val original = (call?.body as? ToolBody.Text)?.text?.text ?: call?.output
                        if (original.isNullOrBlank()) Text("No conversation was saved.") else Markdown(original)
                    }
                }
            }
        }
    }
}
