package ai.caudra.android.computers

import ai.caudra.android.ActionLabel
import ai.caudra.android.chat.SELF_NODE
import ai.caudra.android.review.Loading
import ai.caudra.android.review.Notice
import ai.caudra.android.review.Tone
import ai.caudra.android.review.relativeTime
import android.content.ClipData
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.AutoAwesome
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.Download
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

private const val REFRESH = "Refresh"
private val spacing = Arrangement.spacedBy(12.dp)

/** One computer: Caudra in it, the models it may use, and its sessions. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ComputerScreen(model: ComputersModel, control: ComputerControl, name: String, back: () -> Unit) {
    val machine = model.machine(control.node)
    val computer = control.computer
    val refresh = model::refresh
    ComputerPage(name, back, actions = { IconButton(refresh) { Icon(Icons.Rounded.Refresh, REFRESH) } }) {
        PullToRefreshBox(false, refresh, Modifier.fillMaxSize()) {
            LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(gutter), verticalArrangement = spacing) {
                item("place") {
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        if (computer != null) Pill(computer.state.label, computer.state.tone)
                        if (!machine.online) Pill(OFFLINE, PillTone.Warn)
                        Muted(machine.name)
                    }
                }
                item("node") { NodeSection(model, control, machine, computer) }
                sessions(model, control, computer)
            }
        }
    }
}

@Composable
private fun NodeSection(model: ComputersModel, control: ComputerControl, machine: Machine, computer: Computer?) {
    val status = control.status
    val refusal = control.statusRefusal
    val listing = model.listing(machine.id)
    Column(verticalArrangement = spacing) {
        when {
            !machine.online -> Notice(if (computer == null) OFFLINE_COMPUTER_UNLISTED else OFFLINE_COMPUTER, tone = Tone.Warning)
            computer == null && listing.computers != null -> Notice(NOT_LISTED, tone = Tone.Warning)
            computer == null && listing.refusal != null -> RefusalNotice(listing.refusal, model::refresh)
            computer == null -> Loading(LOADING_COMPUTERS)
            computer.state == RunState.Creating -> Notice(CREATING_COMPUTER)
            computer.lifecycle == null -> Notice(outdatedMachineText(machine.name))
            !computer.hasSessions -> Notice(DRAFT_COMPUTER)
            status == null && refusal == null -> Loading(LOADING_SESSIONS)
            status == null && refusal?.missingRoute == true -> Notice(HUB_OUTDATED, tone = Tone.Warning)
            status == null -> {
                RefusalNotice(refusal, control::refresh)
                if (machine.id != SELF_NODE) Forwarding(model.hubId, computer, machine)
            }
            status.phase == NodePhase.Disabled && !computer.canRunCaudra ->
                Notice(if (machine.id == SELF_NODE) NOT_FOR_DISPOSABLE else NOT_FOR_LINKED_DISPOSABLE)
            else -> {
                RefusalNotice(refusal)
                if (status.phase == NodePhase.Disabled) TurnOn(control, computer, machine, model.hubId) else NodeCard(control, computer, machine, status, model.hubId)
                control.funding?.let { AccessCard(it) { control.chooseModels() } }
            }
        }
    }
}

/** The command that lets this hub reach Caudra in a computer of a linked machine. */
@Composable
private fun Forwarding(hub: String?, computer: Computer, machine: Machine) {
    val command = forwardCommand(hub ?: return, computer.id)
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    Text(forwardText(machine.name), style = MaterialTheme.typography.bodyMedium)
    SelectionContainer { Text(command, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodyMedium) }
    OutlinedButton({ scope.launch { clipboard.setClipEntry(ClipEntry(ClipData.newPlainText(COPY_COMMAND, command))) } }) {
        ActionLabel(Icons.Rounded.ContentCopy, COPY_COMMAND)
    }
}

@Composable
private fun TurnOn(control: ComputerControl, computer: Computer, machine: Machine, hub: String?) = Card(RUN_HERE) {
    val unreached = control.unreached
    Text(RUN_HERE_DETAIL, style = MaterialTheme.typography.bodyMedium)
    Muted(if (computer.up) RUN_HERE_RESTARTS else RUN_HERE_STARTS)
    Muted(DATA_MOVES)
    Muted(NO_SPENDING)
    if (!unreached) BuildStatus(control, machine) else RefusalNotice(control.buildsRefusal, control::refresh)
    RefusalNotice(control.refusal)
    if (unreached || control.refusal != null && machine.id != SELF_NODE) Forwarding(hub, computer, machine)
    Button(control::turnOn, enabled = control.build != null && !unreached && !control.busy) {
        if (control.busy) BusyLabel(TURNING_ON, true) else ActionLabel(Icons.Rounded.AutoAwesome, TURN_ON)
    }
}

/** The build a machine lacks, with its download, or how far that download is. */
@Composable
private fun BuildStatus(control: ComputerControl, machine: Machine) {
    val builds = control.builds
    val refusal = control.buildsRefusal
    val download = builds?.download
    when {
        refusal != null -> RefusalNotice(refusal)
        builds == null -> Unit
        control.hubBuilds?.let { it.revision != builds.revision } == true -> Notice(otherBuildText(machine.name), tone = Tone.Warning)
        builds.archives.isNotEmpty() -> Unit
        download is Download.Running -> {
            Text(DOWNLOADING_BUILD, style = MaterialTheme.typography.bodyMedium)
            val done = fraction(download.progress)
            if (done == null) LinearProgressIndicator(Modifier.fillMaxWidth()) else LinearProgressIndicator({ done }, Modifier.fillMaxWidth())
            Muted(progressText(download.progress))
        }
        else -> {
            Notice(missingBuildText(builds, machine.name))
            if (download is Download.Failed) Notice(download.error, tone = Tone.Danger)
            RefusalNotice(control.downloadRefusal)
            OutlinedButton(control::download) { ActionLabel(Icons.Rounded.Download, DOWNLOAD_BUILD) }
        }
    }
}

@Composable
private fun NodeCard(control: ComputerControl, computer: Computer, machine: Machine, status: NodeStatus, hub: String?) {
    var turningOff by rememberSaveable { mutableStateOf(false) }
    val disposable = computer.kind == ComputerKind.Disposable
    val unreached = control.unreached
    val state = nodeStateText(status.phase, computer.up, disposable, unreached)
    Card(RUN_HERE, state) {
        state.detail?.let { Muted(it) }
        if (status.repair || nodeOutdated(status, control.builds)) {
            Notice("${if (status.repair) NODE_REPAIR else NODE_OUTDATED} ${if (computer.up) NODE_UPDATE_RUNNING else NODE_UPDATE_STOPPED}", tone = Tone.Warning)
            OutlinedButton(control::update, enabled = control.build != null && !control.busy) {
                if (control.busy) BusyLabel(UPDATING_NODE, true) else ActionLabel(Icons.Rounded.Refresh, UPDATE_NODE)
            }
        }
        if (unreached) {
            RefusalNotice(control.buildsRefusal, control::refresh)
            Forwarding(hub, computer, machine)
        } else {
            BuildStatus(control, machine)
        }
        RefusalNotice(control.refusal)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (!disposable && !(unreached && computer.up) && status.phase in setOf(NodePhase.Registered, NodePhase.Disconnected)) {
                OutlinedButton(control::restart, enabled = !control.busy) { BusyLabel(if (computer.up) RESTART_COMPUTER else START_COMPUTER, control.busy) }
            }
            if (status.enrollment != null) TextButton({ turningOff = true }, enabled = !control.busy) { Text(TURN_OFF) }
        }
    }
    if (turningOff) Confirm(TURN_OFF_TITLE, TURN_OFF_DETAIL, TURN_OFF_CONFIRM, { turningOff = false }, control::turnOff)
}

@Composable
private fun AccessCard(funding: Funding, change: () -> Unit) = Card(MODEL_ACCESS) {
    Muted(funding.access?.let(::accessSummary) ?: NO_ACCESS)
    if (funding.access == null) Button(change) { Text(ALLOW_MODELS) } else OutlinedButton(change) { Text(CHANGE_ACCESS) }
}

/** The computer's sessions. While Caudra is off or out of reach, only kept ones show. */
private fun LazyListScope.sessions(model: ComputersModel, control: ComputerControl, computer: Computer?) {
    val sessions = control.sessions
    val kept = sessions.sessions
    val access = control.funding?.access
    val ready = control.target != null && access != null
    val quiet = control.status.let { it == null || it.phase == NodePhase.Disabled } || computer?.hasSessions != true
    val empty = kept != null && kept.isEmpty() && sessions.unlisted.isEmpty()
    if (quiet && (kept == null || empty)) return
    item("sessions") {
        Column(verticalArrangement = spacing) {
            FieldTitle(SESSIONS)
            RefusalNotice(sessions.refusal)
            if (empty) Muted(if (ready) NEW_SESSION_DETAIL else NO_SESSIONS)
            if (ready) Button({ sessions.compose(access); model.show(Page.NewSession) }) { ActionLabel(Icons.Rounded.Add, NEW_SESSION) }
        }
    }
    items(sessions.unlisted, { "answering $it" }) { session ->
        SessionRow(session, null, true) { model.show(Page.Session, session) }
    }
    items(kept.orEmpty(), { "${it.enrollment} ${it.session}" }) { entry ->
        SessionRow(entry.title.ifBlank { entry.session }, entry, sessions.isAnswering(entry.session)) { model.show(Page.Session, entry.session) }
    }
    if (sessions.more) item("older") { OutlinedButton(sessions::older) { Text(OLDER_SESSIONS) } }
    if (!empty) item("note") { Muted(KEPT_INSIDE_NOTE) }
}

@Composable
private fun SessionRow(title: String, entry: SessionEntry?, answering: Boolean, open: () -> Unit) {
    ListItem(
        headlineContent = { Text(title) },
        supportingContent = {
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                if (entry != null) Text(listOf(entry.model, turnsText(entry.turns), relativeTime(entry.updatedAt)).joinToString(" · "))
                Row {
                    if (answering) Pill(ANSWERING, PillTone.Busy) else if (entry?.incomplete == true) Pill(INCOMPLETE, PillTone.Warn)
                }
            }
        },
        modifier = Modifier.clickable(onClick = open),
    )
}
