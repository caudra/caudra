package ai.caudra.android.chat

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.sizeIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.HourglassTop
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role as SemanticRole
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

@Composable
internal fun RunningButton(count: Int, compact: Boolean, open: () -> Unit) {
    val label = "$count running"
    TextButton(open, Modifier.sizeIn(minWidth = 48.dp, minHeight = 48.dp), contentPadding = PaddingValues(horizontal = 6.dp)) {
        if (compact) {
            Icon(Icons.Rounded.HourglassTop, null, Modifier.size(18.dp))
            Text("$count", Modifier.padding(start = 4.dp).clearAndSetSemantics { contentDescription = label })
        } else Text(label)
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun RunningSheet(
    work: RunningWork, asks: List<Ask>, inspect: (Child) -> Unit,
    read: suspend (OutputRef, ChildRef?) -> List<OutputSection>, close: () -> Unit,
) {
    val waiting = asks.mapTo(mutableSetOf()) { it.sessionId }
    val owners = work.agents.associateBy { it.ref }
    ModalBottomSheet(onDismissRequest = close, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        LazyColumn(Modifier.fillMaxWidth(), contentPadding = PaddingValues(horizontal = 20.dp, vertical = 8.dp)) {
            item {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Running now", Modifier.weight(1f).semantics { heading() }, style = MaterialTheme.typography.titleLarge)
                    TextButton(close) { Text("Close") }
                }
            }
            items(work.agents.sortedByDescending { it.sessionId in waiting }, key = { "agent:${it.ref}" }) { agent ->
                val awaiting = agent.sessionId in waiting
                val status = when {
                    awaiting -> "Needs your input"
                    agent.stopping -> "Stopping"
                    else -> agent.activity
                }
                RunningRow(
                    toolIcon("task"), agent.label, status, agent.background, Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                    Modifier.clickable(role = SemanticRole.Button, onClickLabel = "Inspect agent") { inspect(agent) }, awaiting,
                )
            }
            items(work.shells, key = { "shell:${it.agent}:${it.callId}" }) { shell ->
                val owner = shell.agent?.let { owners[it]?.label ?: "Subagent" } ?: "Main chat"
                ShellRow(shell, owner) { read(it, shell.agent) }
            }
            if (work.unnamed > 0) item {
                val commands = if (work.unnamed == 1) "shell command" else "shell commands"
                Text("${work.unnamed} $commands without details", style = MaterialTheme.typography.bodyMedium)
            }
            if (work.count == 0) item { Text("Nothing is running.") }
        }
    }
}

@Composable
private fun ShellRow(shell: RunningShell, owner: String, read: suspend (OutputRef) -> List<OutputSection>) {
    val call = shell.call?.takeIf { it.expandable }
    var expanded by rememberSaveable { mutableStateOf(false) }
    val toggle = if (call == null) Modifier else Modifier
        .semantics { stateDescription = if (expanded) "Expanded" else "Collapsed" }
        .clickable(role = SemanticRole.Button, onClickLabel = if (expanded) "Hide details" else "Show details") { expanded = !expanded }
    val arrow = when {
        call == null -> null
        expanded -> Icons.Rounded.ExpandLess
        else -> Icons.Rounded.ExpandMore
    }
    val title = if (expanded && call?.script != null) "Shell" else shell.command
    RunningRow(toolIcon("shell"), title, owner, shell.background, arrow, toggle)
    if (expanded && call != null) CardBody(call, read)
}

@Composable
private fun RunningRow(
    icon: ImageVector, title: String, detail: String?, background: Boolean, arrow: ImageVector?, modifier: Modifier, awaiting: Boolean = false,
) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Row(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp)).then(modifier).heightIn(min = 48.dp).padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        ToolIcon(icon, if (awaiting) ToolTone.Warning else ToolTone.Running)
        Column(Modifier.weight(1f)) {
            Text(title, style = MaterialTheme.typography.titleSmall, maxLines = 2, overflow = TextOverflow.Ellipsis)
            val status = listOfNotNull(detail, "Background".takeIf { background }).joinToString(" · ")
            if (status.isNotEmpty()) Text(status, style = MaterialTheme.typography.labelMedium, color = if (awaiting) warningColor() else muted)
        }
        if (arrow != null) Icon(arrow, null, tint = muted)
    }
}
