package ai.caudra.android.spaces

import ai.caudra.android.chat.oneLine
import ai.caudra.android.computers.BusyLabel
import ai.caudra.android.review.Load
import ai.caudra.android.review.Loading
import ai.caudra.android.review.Notice
import ai.caudra.android.review.Tone
import ai.caudra.android.review.load
import ai.caudra.android.review.value
import android.widget.Toast
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

private const val CHECKING = "Checking what this changes…"
private const val NOT_SANDBOXED = "Caudra checks each command before it runs, but does not sandbox it. " +
    "Agents here can also change files on this machine, so they can still get around this limit."

/** Asks whether a space may allow what it blocks. */
internal val LocalAllowInSpace = compositionLocalOf<(Space, SpaceBlock) -> Unit> { { _, _ -> } }

/** The buttons of a card about something a space blocked, as long as the open hub has that space.
 * `named` puts that thing on its button, for a card that does not say what it was. */
@Composable
internal fun AllowInSpace(block: SpaceBlock, named: Boolean = false) {
    val space = LocalSpaces.current?.get(block.space) ?: return
    val ask = LocalAllowInSpace.current
    DisableSelection {
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            for (offer in block.offers) {
                val item = if (named || offer != block) "${oneLine(offer.item)} " else ""
                OutlinedButton({ ask(space, offer) }) { Text("Allow ${item}in ${space.name}") }
            }
        }
    }
}

/** What allowing `block` in `space` means, with the other entries that go for it. */
internal fun allowLines(space: Space, block: SpaceBlock, removed: List<String>): List<String> = buildList {
    add("This changes the limits for every session in this space and its inner spaces.")
    removed.filter { it != block.item }.mapTo(this) { "Removes the entry $it." }
    if (block.shell) add("An agent with shell on this machine runs as you and can get around a space.")
    else if (block.reads && space.writes) add(NOT_SANDBOXED)
}

internal fun allowedText(space: Space, block: SpaceBlock, written: Written): String =
    if (written.change == null) "${space.name} allows this already."
    else "${space.name} allows ${oneLine(block.item)} now. Ask the agent to try again."

/** `asked` is the space the card named, for when the hub has it no more. */
@Composable
internal fun AllowDialog(spaces: SpacesModel, asked: Space, block: SpaceBlock, close: () -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val space = spaces.tree?.get(asked.id) ?: asked
    var preview by remember { mutableStateOf<Load<Written>>(Load.Loading) }
    suspend fun check() {
        preview = Load.Loading
        preview = load { spaces.preview(block) }
    }
    LaunchedEffect(Unit) { check() }
    ChangeDialog(
        "Allow ${oneLine(block.item)} in ${space.path}?", "Allow", preview is Load.Done, close, failed = { check() },
        change = {
            val written = spaces.change { allow(block, preview.value!!.revision) }
            Toast.makeText(context, allowedText(space, block, written), Toast.LENGTH_LONG).show()
        },
    ) {
        when (val seen = preview) {
            Load.Loading -> Loading(CHECKING)
            is Load.Failed -> Notice(seen.message, tone = Tone.Danger) { scope.launch { check() } }
            is Load.Done -> allowLines(space, block, seen.value.removed).forEach { Text(it) }
        }
    }
}

/** A question whose `change` is sent once per tap. It stays open with the reason when that fails. */
@Composable
internal fun ChangeDialog(
    title: String, label: String, ready: Boolean, close: () -> Unit, change: suspend () -> Unit, failed: suspend () -> Unit = {},
    content: @Composable () -> Unit,
) {
    val scope = rememberCoroutineScope()
    var problem by remember { mutableStateOf<String?>(null) }
    var sending by remember { mutableStateOf(false) }
    val send: () -> Unit = {
        sending = true
        problem = null
        scope.launch {
            problem = (load(change) as? Load.Failed)?.message
            sending = false
            if (problem == null) close() else failed()
        }
    }
    AlertDialog(
        onDismissRequest = { if (!sending) close() },
        title = { Text(title) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                problem?.let { Notice(it, Modifier.semantics { liveRegion = LiveRegionMode.Assertive }, Tone.Danger) }
                content()
            }
        },
        confirmButton = { TextButton(send, enabled = ready && !sending) { BusyLabel(label, sending) } },
        dismissButton = { TextButton(close, enabled = !sending) { Text("Cancel") } },
    )
}
