package ai.caudra.android.computers

import ai.caudra.android.ActionLabel
import ai.caudra.android.chat.Markdown
import ai.caudra.android.chat.WORKDIR
import ai.caudra.android.chat.callText
import ai.caudra.android.review.Loading
import ai.caudra.android.review.Notice
import ai.caudra.android.review.Tone
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.sizeIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.Send
import androidx.compose.material.icons.rounded.Build
import androidx.compose.material.icons.rounded.Delete
import androidx.compose.material.icons.rounded.HourglassEmpty
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp

private const val TOOL_RUNNING = "Running"
private const val TOOL_DONE = "Done"
private const val SHOWN_OUTPUT = 20_000
private const val OUTPUT_CUT = "Only the start of this output is shown."
private val spacing = Arrangement.spacedBy(12.dp)

/** TalkBack skips a node without a size. */
private val announced = 1.dp

/** One session: the hub's copy, the turn it answers now, and a prompt to continue it while the computer is connected. */
@Composable
internal fun SessionScreen(control: ComputerControl, open: OpenSession, place: String, back: () -> Unit) {
    val sessions = control.sessions
    val turn = sessions.turnOf(open.session)
    val running = turn?.running == true
    val entry = open.entry
    val transcript = open.transcript
    val joined = remember(transcript, turn, open.began) {
        joinTurn(transcript?.blocks.orEmpty(), turn, turn?.running == false && transcript?.holdsTurnSince(open.began) == true)
    }
    val past = if (entry == null && turn != null) sessions.follower.past else emptyList()
    val title = entry?.title?.ifBlank { null } ?: turn?.prompt?.lineSequence()?.first()?.ifBlank { null } ?: open.session
    var deleting by rememberSaveable { mutableStateOf(false) }
    val list = rememberLazyListState()
    var pinned by remember { mutableStateOf(false) }
    LaunchedEffect(list) {
        snapshotFlow { list.isScrollInProgress to list.canScrollForward }.collect { (moving, below) -> if (moving) pinned = !below }
    }
    LaunchedEffect(running) { if (running) pinned = true }
    LaunchedEffect(control.target, turn?.status) { if (!running) control.readServers() }
    LaunchedEffect(turn, transcript) {
        val last = list.layoutInfo.totalItemsCount - 1
        if (running && pinned && last > 0) list.scrollToItem(last)
    }
    ComputerPage(title, back, BACK_TO_SESSIONS, actions = {
        if (entry != null && !running) IconButton({ deleting = true }) { Icon(Icons.Rounded.Delete, DELETE_COPY) }
    }) {
        LazyColumn(Modifier.fillMaxSize(), list, PaddingValues(gutter), verticalArrangement = spacing) {
            item("place") {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Muted(place)
                    TurnPill(running, turn, entry)
                    RefusalNotice(open.deleteRefusal)
                    RefusalNotice(open.refusal)
                    if (transcript?.incomplete == true && !running) Notice(INCOMPLETE_DETAIL, tone = Tone.Warning)
                }
            }
            if (turn == null && transcript == null && open.refusal == null && (entry != null || sessions.sessions == null)) {
                item("opening") { Loading(OPENING_SESSION) }
            }
            past.forEachIndexed { index, earlier -> turnBlocks("past $index", joinTurn(emptyList(), earlier, copied = false), running = false) }
            turnBlocks("now", joined, running)
            if (transcript?.more == true) item("more") { OutlinedButton({ sessions.moreMessages(open) }) { Text(MORE_MESSAGES) } }
            if (turn != null) items(turn.asks, { "ask ${it.id}" }) { ask -> ApprovalCard(ask, sessions.replies[ask.id]) { sessions.reply(ask.id, it) } }
            item("end") { SessionEnd(control, open, turn) }
        }
    }
    if (deleting) Confirm(DELETE_COPY_TITLE, DELETE_COPY_DETAIL, DELETE_COPY_CONFIRM, { deleting = false }) { sessions.delete(open, back) }
}

/** Tells whether the session answers. TalkBack reads each change, also one that shows nothing new. */
@Composable
private fun TurnPill(running: Boolean, turn: LiveTurn?, entry: SessionEntry?) {
    val said = when {
        running -> ANSWERING
        turn != null && turnEndText(turn.status) == null -> ANSWER_FINISHED
        else -> null
    }
    Box(if (said == null) Modifier else Modifier.sizeIn(announced, announced).clearAndSetSemantics { liveRegion = LiveRegionMode.Polite; contentDescription = said }) {
        if (running) Pill(ANSWERING, PillTone.Busy) else if (entry?.incomplete == true) Pill(INCOMPLETE, PillTone.Warn)
    }
}

/** How the turn ended, why the app lost sight of it, and what the person can do next. */
@Composable
private fun SessionEnd(control: ComputerControl, open: OpenSession, turn: LiveTurn?) {
    val sessions = control.sessions
    val target = control.target
    val access = control.funding?.access
    Column(verticalArrangement = spacing) {
        turn?.let { turnEndText(it.status) }?.let { Notice(it.text, Modifier.semantics { liveRegion = LiveRegionMode.Polite }, it.tone) }
        if (turn != null) RefusalNotice(sessions.follower.lost)
        RefusalNotice(open.stopRefusal)
        when {
            turn?.running == true -> OutlinedButton({ sessions.stop(open) }) { ActionLabel(Icons.Rounded.Stop, STOP_TURN) }
            target == null || access == null -> Notice(READ_ONLY_COPY)
            else -> {
                PromptField(open.form)
                TurnOptions(open.form, access, control.servers, open.entry?.model)
                TurnRefusal(open.form)
                Button({ sessions.resume(target, access, open) }, enabled = open.form.prompt.isNotBlank() && !open.form.busy) {
                    if (open.form.busy) BusyLabel(SEND_PROMPT, true) else ActionLabel(Icons.AutoMirrored.Rounded.Send, SEND_PROMPT)
                }
            }
        }
    }
}

private fun LazyListScope.turnBlocks(key: String, turn: JoinedTurn, running: Boolean) {
    items(turn.blocks, { "$key ${it.id}" }) { KeptBlockView(it) }
    turn.prompt?.let { prompt -> item("$key prompt") { Message(YOU) { Said(prompt) } } }
    if (turn.live.isNotEmpty()) item("$key who") { SpeakerName(CAUDRA) }
    itemsIndexed(turn.live, { index, _ -> "$key live $index" }) { index, block -> LiveBlockView(block, running && index == turn.live.lastIndex) }
}

@Composable
private fun SpeakerName(name: String) {
    Text(name, Modifier.semantics { heading() }, style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.primary)
}

@Composable
private fun Said(text: String) = SelectionContainer { Text(text, style = MaterialTheme.typography.bodyLarge) }

@Composable
private fun Message(who: String, content: @Composable () -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        SpeakerName(who)
        content()
    }
}

@Composable
private fun LiveBlockView(block: LiveBlock, streaming: Boolean) {
    when (block) {
        is LiveBlock.Text -> Markdown(block.text, streaming = streaming)
        is LiveBlock.Note -> Muted(block.text)
        is LiveBlock.Tool -> ToolLine(block.name, block.state)
    }
}

@Composable
private fun ToolLine(name: String, state: ToolState) {
    val colors = MaterialTheme.colorScheme
    val told = when (state) {
        ToolState.Running -> TOOL_RUNNING
        ToolState.Done -> TOOL_DONE
        ToolState.Failed -> TOOL_FAILED
    }
    Row(
        Modifier.semantics(mergeDescendants = true) { stateDescription = told },
        horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(if (state == ToolState.Running) Icons.Rounded.HourglassEmpty else Icons.Rounded.Build, null, Modifier.size(18.dp), tint = colors.onSurfaceVariant)
        Text(name, style = MaterialTheme.typography.bodyMedium, fontFamily = FontFamily.Monospace, color = colors.onSurfaceVariant)
        if (state == ToolState.Failed) Text(TOOL_FAILED, style = MaterialTheme.typography.bodyMedium, color = colors.error)
    }
}

@Composable
private fun KeptBlockView(block: KeptBlock) {
    when (block) {
        is KeptBlock.Tool -> Folded({
            ToolLine(block.name, if (block.failed) ToolState.Failed else ToolState.Done)
        }, block.partial) { block.output?.let { Output(it) } }
        is KeptBlock.Message -> when (block.speaker) {
            Speaker.User, Speaker.Assistant -> Message(if (block.speaker == Speaker.User) YOU else CAUDRA) {
                if (block.speaker == Speaker.User) Said(block.text) else Markdown(block.text)
                if (block.partial) Muted(PARTIAL_DETAIL)
            }
            Speaker.Summary, Speaker.Reasoning -> Folded({
                Muted(if (block.speaker == Speaker.Summary) SUMMARY else REASONING)
            }, block.partial) { Markdown(block.text) }
        }
    }
}

@Composable
private fun Folded(title: @Composable () -> Unit, partial: Boolean, content: @Composable () -> Unit) {
    var open by rememberSaveable { mutableStateOf(false) }
    Column {
        FoldHeader(open, { open = !open }) { title() }
        if (open) {
            content()
            if (partial) Muted(PARTIAL_DETAIL)
        }
    }
}

@Composable
private fun Output(text: String) {
    val colors = MaterialTheme.colorScheme
    SelectionContainer {
        Text(
            text.take(SHOWN_OUTPUT), Modifier.fillMaxWidth().clip(MaterialTheme.shapes.small).background(colors.surfaceContainerHigh).padding(12.dp),
            style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace,
        )
    }
    if (text.length > SHOWN_OUTPUT) Muted(OUTPUT_CUT)
}

/** A tool call that waits for the person. Its buttons stay off from an answer until the turn goes on or refuses it. */
@Composable
private fun ApprovalCard(ask: Ask, reply: Reply?, answer: (Approval) -> Unit) = Card("$APPROVAL: ${ask.tool}") {
    val enabled = reply == null || reply.refusal != null
    val call = remember(ask) { callText(ask.input, ask.scopes) }
    call.command?.let { Output(it) }
    call.workdir?.let { Muted("$WORKDIR: $it") }
    for (scope in call.scopes) Text(scope, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
    call.input?.let { Output(it) }
    if (ask.cut) Notice(APPROVAL_CUT, tone = Tone.Warning)
    RefusalNotice(reply?.refusal)
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Button({ answer(Approval.Allow) }, enabled = enabled) { Text(ALLOW_ONCE) }
        OutlinedButton({ answer(Approval.AllowTurn) }, enabled = enabled) { Text(ALLOW_TURN) }
        OutlinedButton({ answer(Approval.Deny) }, enabled = enabled) { Text(DENY) }
    }
}
