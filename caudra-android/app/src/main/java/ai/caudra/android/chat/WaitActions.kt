package ai.caudra.android.chat

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

private const val SWITCH_MODEL = "Switch model"
private const val ANY_MODEL = ""
private val NOTE_WIDTH = 280.dp

/** What a chat can do about its waiting request, each null where its host does not offer it. */
internal class WaitActions(val sendAgain: (() -> Unit)?, val switchModel: (() -> Unit)?)

/** The actions for the request of [taskId], or of the chat itself, and the sheet a model is picked in. */
@Composable
internal fun waitActions(state: ChatState, controller: ChatController, taskId: String? = null): WaitActions? {
    var picking by remember { mutableStateOf(false) }
    val controls = state.controls
    val models = controls?.option(MODEL_OPTION)?.let { if (taskId == null) it else it.copy(current = ANY_MODEL) }
    if (picking && models != null) ChoiceSheet(controls, models, { picking = false }) {
        picking = false
        controller.switchModel(it, taskId)
    }
    if (state.phase != Phase.Ready || state.stopping) return null
    val features = controller.side.features
    return WaitActions(
        if (RETRY_NOW_FEATURE in features) ({ controller.sendAgain(taskId) }) else null,
        if (LIVE_SWITCH_FEATURE in features && models != null) ({ picking = true }) else null,
    )
}

/** What there is to know and do about a wait: its [model], and once [words] offer it, the [actions]. */
@Composable
internal fun WaitDetails(words: WaitWords, model: String?, actions: WaitActions?, close: () -> Unit) {
    Column {
        if (model != null) Text(model, Modifier.padding(horizontal = 16.dp, vertical = 8.dp), style = MaterialTheme.typography.bodyMedium)
        val offer = words.offer ?: return@Column
        if (actions?.sendAgain == null && actions?.switchModel == null) return@Column
        Text(offer.note, Modifier.widthIn(max = NOTE_WIDTH).padding(horizontal = 16.dp, vertical = 8.dp),
            style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        actions.sendAgain?.let { DropdownMenuItem({ Text(offer.label) }, { close(); it() }) }
        actions.switchModel?.let { DropdownMenuItem({ Text(SWITCH_MODEL) }, { close(); it() }) }
    }
}
