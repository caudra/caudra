package ai.caudra.android.computers

import ai.caudra.android.review.Loaded
import ai.caudra.android.review.Notice
import ai.caudra.android.review.Tone
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp

private const val NOT_CONNECTED = "Model access can change only while Caudra in this computer is connected."
private val moreFields = listOf(LimitField.Tokens to TOKEN_LIMIT, LimitField.Attempts to REQUEST_LIMIT, LimitField.Concurrent to CONCURRENT_LIMIT)

/** Chooses the models a computer's sessions may use, what they may cost, who may start a turn and where transcripts are
 * kept. */
@Composable
internal fun ModelAccessScreen(control: ComputerControl, back: () -> Unit) = ComputerPage(MODEL_ACCESS, back) {
    val form = control.access
    val funding = control.funding
    Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(gutter), verticalArrangement = Arrangement.spacedBy(gutter)) {
        Muted(MODEL_ACCESS_DETAIL)
        if (form == null || funding == null) Notice(NOT_CONNECTED, tone = Tone.Warning)
        else Loaded(form.choices, LOADING_SESSIONS, { control.readModels(form) }) { choices -> Form(control, form, funding, choices) }
    }
}

@Composable
private fun Form(control: ComputerControl, form: AccessForm, funding: Funding, choices: List<ModelChoice>) {
    val draft = form.draft ?: accessDraft(funding, choices)
    val (turn, day) = limitProblems(draft)
    val access = accessOf(draft, choices, funding.access)
    var more by rememberSaveable { mutableStateOf(false) }
    val enabled = !form.busy

    @Composable
    fun limits(field: LimitField, label: String) {
        val keyboard = if (field == LimitField.Cost) KeyboardType.Decimal else KeyboardType.Number
        ProblemField("$TURN_LIMITS: $label", draft.parent[field], { form.draft = draft.copy(parent = draft.parent.with(field, it)) }, turn[field], enabled, keyboard = keyboard)
        ProblemField("$DAILY_LIMITS: $label", draft.daily[field], { form.draft = draft.copy(daily = draft.daily.with(field, it)) }, day[field], enabled, keyboard = keyboard)
    }

    Column(verticalArrangement = Arrangement.spacedBy(gutter)) {
        if (choices.isEmpty()) Notice(NO_CHOICES, tone = Tone.Warning) else Column {
            FieldTitle(MODELS)
            for (choice in choices) {
                val chosen = choice.key in draft.chosen
                ModelRow(choice, chosen, enabled && (chosen || draft.chosen.size < MAX_MODELS)) {
                    form.draft = draft.copy(chosen = if (it) draft.chosen + choice.key else draft.chosen - choice.key)
                }
            }
        }
        limits(LimitField.Cost, COST_LIMIT)
        FoldHeader(more, { more = !more }) { Text(MORE_LIMITS) }
        if (more) for ((field, label) in moreFields) limits(field, label)
        Choices(
            WHO_STARTS, draft.initiation,
            listOf(Choice(Initiation.Guest, FROM_GUEST, FROM_GUEST_DETAIL), Choice(Initiation.Hub, FROM_HUB, FROM_HUB_DETAIL)), enabled,
        ) { form.draft = draft.copy(initiation = it) }
        RetentionChoices(draft.retention, enabled) { form.draft = draft.copy(retention = it) }
        if (funding.access != null) Muted(ACCESS_ENDS_TURNS)
        RefusalNotice(form.refusal)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Button({ access?.let { control.allow(form, it) } }, enabled = enabled && access != null) { BusyLabel(SAVE_ACCESS, form.busy) }
            if (funding.access != null) TextButton({ control.allow(form, null) }, enabled = enabled) {
                Text(REMOVE_ACCESS, color = MaterialTheme.colorScheme.error)
            }
        }
    }
}

@Composable
private fun ModelRow(choice: ModelChoice, chosen: Boolean, enabled: Boolean, choose: (Boolean) -> Unit) {
    Row(
        Modifier.fillMaxWidth().heightIn(min = touchTarget).toggleable(chosen, enabled = enabled, role = Role.Checkbox, onValueChange = choose)
            .padding(vertical = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Checkbox(chosen, null, enabled = enabled)
        Column(Modifier.weight(1f)) {
            Text(choice.key.model, style = MaterialTheme.typography.bodyLarge)
            Muted(choiceDetail(choice))
        }
    }
}
