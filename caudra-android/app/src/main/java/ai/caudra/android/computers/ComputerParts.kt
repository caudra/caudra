package ai.caudra.android.computers

import ai.caudra.android.review.Notice
import ai.caudra.android.review.Tone
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

private const val EXPANDED = "Expanded"
private const val COLLAPSED = "Collapsed"
internal val gutter = 16.dp
internal val touchTarget = 48.dp
private val contentWidth = 780.dp

/** A page with a way back, whose content keeps a readable width and stays above the keyboard. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ComputerPage(title: String, back: () -> Unit, backLabel: String = BACK, actions: @Composable RowScope.() -> Unit = {}, content: @Composable () -> Unit) {
    Scaffold(
        Modifier.imePadding(),
        topBar = {
            TopAppBar(
                title = { Text(title, Modifier.semantics { heading() }, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                navigationIcon = { IconButton(back) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, backLabel) } },
                actions = actions,
            )
        },
    ) { padding ->
        Box(Modifier.fillMaxSize().padding(padding), Alignment.TopCenter) {
            Box(Modifier.fillMaxSize().widthIn(max = contentWidth)) { content() }
        }
    }
}

@Composable
internal fun Card(title: String, pill: NodeText? = null, content: @Composable ColumnScope.() -> Unit) {
    Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.surfaceContainer) {
        Column(Modifier.padding(gutter), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(title, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
                pill?.let { Pill(it.label, it.tone) }
            }
            content()
        }
    }
}

@Composable
internal fun Muted(text: String, modifier: Modifier = Modifier) {
    Text(text, modifier, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
internal fun Pill(label: String, tone: PillTone, modifier: Modifier = Modifier) {
    val colors = MaterialTheme.colorScheme
    val (container, content) = when (tone) {
        PillTone.Muted -> colors.surfaceContainerHigh to colors.onSurfaceVariant
        PillTone.Ok -> colors.secondaryContainer to colors.onSecondaryContainer
        PillTone.Warn -> colors.tertiaryContainer to colors.onTertiaryContainer
        PillTone.Busy -> colors.primaryContainer to colors.onPrimaryContainer
    }
    Surface(modifier, color = container, contentColor = content, shape = RoundedCornerShape(8.dp)) {
        Text(label, Modifier.padding(horizontal = 8.dp, vertical = 2.dp), style = MaterialTheme.typography.labelMedium)
    }
}

/** Why a call failed, read out as soon as it shows. */
@Composable
internal fun RefusalNotice(refusal: Refusal?, retry: (() -> Unit)? = null) {
    if (refusal != null) Notice(refusal.text, Modifier.semantics { liveRegion = LiveRegionMode.Assertive }, Tone.Danger, retry)
}

/** The label of a button whose call runs while `busy`. */
@Composable
internal fun RowScope.BusyLabel(label: String, busy: Boolean) {
    if (busy) CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
    Text(label, if (busy) Modifier.padding(start = 8.dp) else Modifier)
}

@Composable
internal fun Confirm(title: String, detail: String, label: String, dismiss: () -> Unit, confirm: () -> Unit) {
    AlertDialog(
        onDismissRequest = dismiss, title = { Text(title) }, text = { Text(detail) },
        confirmButton = { TextButton({ dismiss(); confirm() }) { Text(label, color = MaterialTheme.colorScheme.error) } },
        dismissButton = { TextButton(dismiss) { Text(CANCEL) } },
    )
}

internal data class Choice<T>(val value: T, val label: String, val detail: String)

@Composable
internal fun FieldTitle(text: String) {
    Text(text, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleSmall)
}

@Composable
internal fun <T> Choices(title: String, value: T, choices: List<Choice<T>>, enabled: Boolean, choose: (T) -> Unit) {
    Column(Modifier.selectableGroup()) {
        FieldTitle(title)
        for (choice in choices) {
            Row(
                Modifier.fillMaxWidth().heightIn(min = touchTarget)
                    .selectable(choice.value == value, enabled = enabled, role = Role.RadioButton) { choose(choice.value) }
                    .padding(vertical = 8.dp),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                RadioButton(choice.value == value, null, enabled = enabled)
                Column(Modifier.weight(1f)) {
                    Text(choice.label, style = MaterialTheme.typography.bodyLarge)
                    if (choice.detail.isNotEmpty()) Muted(choice.detail)
                }
            }
        }
    }
}

@Composable
internal fun CheckRow(label: String, detail: String?, checked: Boolean, enabled: Boolean, change: (Boolean) -> Unit) {
    Row(
        Modifier.fillMaxWidth().heightIn(min = touchTarget).toggleable(checked, enabled = enabled, role = Role.Checkbox, onValueChange = change)
            .padding(vertical = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = if (detail == null) Alignment.CenterVertically else Alignment.Top,
    ) {
        Checkbox(checked, null, enabled = enabled)
        Column(Modifier.weight(1f)) {
            Text(label, style = MaterialTheme.typography.bodyLarge)
            detail?.let { Muted(it) }
        }
    }
}

@Composable
internal fun RetentionChoices(value: Retention, enabled: Boolean, choose: (Retention) -> Unit) = Choices(
    KEEPING, value,
    listOf(Choice(Retention.Hub, KEEP_ON_HUB, KEEP_ON_HUB_DETAIL), Choice(Retention.GuestOnly, KEEP_INSIDE, KEEP_INSIDE_DETAIL)), enabled, choose,
)

/** The MCP servers the computer offers, and those picked before that it no longer does, so they can be dropped. */
@Composable
private fun ServerChoices(form: TurnForm, offered: List<String>) {
    val names = (offered + form.servers).distinct()
    if (names.isEmpty()) return
    Column {
        FieldTitle(SERVERS)
        Muted(SERVERS_DETAIL)
        for (name in names) CheckRow(name, null, name in form.servers, !form.busy) {
            form.servers = if (it) form.servers + name else form.servers - name
        }
    }
}

/** The model, what tools may do and the MCP servers, which go with each turn. */
@Composable
internal fun TurnOptions(form: TurnForm, access: ModelAccess, servers: List<String>, last: String? = null) {
    Choices(MODEL, form.selection(access, last), access.models.map { Choice(it.key, it.key.model, it.key.account) }, !form.busy) { form.model = it }
    Choices(
        TOOLS, form.tools,
        listOf(Choice(ToolAccess.ReadOnly, READ_ONLY, READ_ONLY_DETAIL), Choice(ToolAccess.Ask, ASK_FIRST, ASK_FIRST_DETAIL)), !form.busy,
    ) { form.tools = it }
    ServerChoices(form, servers)
}

/** Why a prompt did not start a turn, or may have although the hub never answered. */
@Composable
internal fun TurnRefusal(form: TurnForm) {
    RefusalNotice(form.refusal)
    if (form.unclear) Notice(MAY_HAVE_STARTED, tone = Tone.Warning)
}

@Composable
internal fun PromptField(form: TurnForm) {
    OutlinedTextField(
        form.prompt, { form.prompt = it }, Modifier.fillMaxWidth(), enabled = !form.busy, label = { Text(PROMPT) },
        minLines = 2, maxLines = 8,
    )
}

@Composable
internal fun ProblemField(
    label: String, value: String, change: (String) -> Unit, problem: String?, enabled: Boolean, hint: String? = null, keyboard: KeyboardType = KeyboardType.Text,
) {
    val below = problem ?: hint
    OutlinedTextField(
        value, change, Modifier.fillMaxWidth(), enabled = enabled, label = { Text(label) }, isError = problem != null, singleLine = true,
        supportingText = below?.let { { Text(it) } }, keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, keyboardType = keyboard),
    )
}

/** A line that shows or hides what follows it. */
@Composable
internal fun FoldHeader(open: Boolean, toggle: () -> Unit, content: @Composable RowScope.() -> Unit) {
    Row(
        Modifier.fillMaxWidth().heightIn(min = touchTarget).toggleable(open, role = Role.Button) { toggle() }
            .semantics { stateDescription = if (open) EXPANDED else COLLAPSED },
        horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(if (open) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore, null, Modifier.size(20.dp))
        content()
    }
}
