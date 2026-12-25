package ai.caudra.android.spaces

import ai.caudra.android.computers.BusyLabel
import ai.caudra.android.computers.ComputerPage
import ai.caudra.android.computers.Pill
import ai.caudra.android.computers.PillTone
import ai.caudra.android.computers.ProblemField
import ai.caudra.android.computers.gutter
import ai.caudra.android.review.Load
import ai.caudra.android.review.Loading
import ai.caudra.android.review.Notice
import ai.caudra.android.review.Tone
import ai.caudra.android.review.load
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

internal const val SPACES = "Spaces"
private const val REFRESH = "Refresh spaces"
private const val READING = "Reading the spaces…"
private const val PAUSE = "Pause"
private const val PAUSE_DETAIL = "This stops the work in it and in the spaces inside it. Nothing starts there until you resume it. " +
    "A linked machine that is offline pauses the space when it connects."
private const val RESUME = "Resume"
private const val RAISE_BUDGET = "Raise budget"
private const val NOT_DOLLARS = "Write the dollars as a number, such as 20 or 7.50."
private const val NOT_TOKENS = "Write the tokens as a whole number, such as 5,000,000."
private val indent = 16.dp

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun Spaces(spaces: SpacesModel, back: () -> Unit) {
    val scope = rememberCoroutineScope()
    val tree = spaces.tree
    var pausing by remember { mutableStateOf<Space?>(null) }
    var raising by remember { mutableStateOf<Space?>(null) }
    var resuming by remember { mutableStateOf<String?>(null) }
    var refused by remember { mutableStateOf<String?>(null) }
    val refresh: () -> Unit = {
        refused = null
        scope.launch { spaces.read() }
    }
    fun resume(space: Space, revision: Long) {
        resuming = space.id
        refused = null
        scope.launch {
            refused = (load { spaces.change { pause(space.id, false, revision) } } as? Load.Failed)?.message
            resuming = null
        }
    }
    BackHandler(onBack = back)
    LaunchedEffect(spaces) { spaces.read() }
    ComputerPage(SPACES, back, actions = { IconButton(refresh, enabled = !spaces.reading) { Icon(Icons.Rounded.Refresh, REFRESH) } }) {
        Column {
            refused?.let { Notice(it, Modifier.padding(gutter).semantics { liveRegion = LiveRegionMode.Assertive }, Tone.Danger) }
            PullToRefreshBox(spaces.reading, refresh, Modifier.fillMaxSize()) {
                LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = gutter)) {
                    val problem = spaces.problem
                    if (problem != null) item { Notice(problem, Modifier.padding(gutter), Tone.Danger, refresh) }
                    else if (tree == null) item { Loading(READING) }
                    if (tree != null) items(tree.spaces, { it.id }) { space ->
                        SpaceRow(tree, space, resuming, { pausing = space }, { resume(space, tree.revision) }) { raising = space }
                    }
                }
            }
        }
    }
    if (tree == null) return
    pausing?.let { PauseDialog(spaces, tree, tree[it.id] ?: it) { pausing = null } }
    raising?.let { RaiseDialog(spaces, tree, tree[it.id] ?: it) { raising = null } }
}

@Composable
private fun SpaceRow(tree: SpaceTree, space: Space, resuming: String?, pause: () -> Unit, resume: () -> Unit, raise: () -> Unit) {
    val enabled = resuming == null
    ListItem(
        headlineContent = { Text(space.name) },
        supportingContent = {
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(spendText(space))
                pauseText(tree, space)?.let { Pill(it, PillTone.Warn) }
                if (space.budget != null) OutlinedButton(raise, Modifier.semantics { contentDescription = "$RAISE_BUDGET of ${space.name}" }, enabled) {
                    Text(RAISE_BUDGET)
                }
            }
        },
        trailingContent = {
            if (space.paused) TextButton(resume, Modifier.semantics { contentDescription = "$RESUME ${space.name}" }, enabled) {
                BusyLabel(RESUME, resuming == space.id)
            } else if (tree.canPause(space)) TextButton(pause, Modifier.semantics { contentDescription = "$PAUSE ${space.name}" }, enabled) { Text(PAUSE) }
        },
        modifier = Modifier.padding(start = indent * space.depth),
    )
}

@Composable
private fun PauseDialog(spaces: SpacesModel, tree: SpaceTree, space: Space, close: () -> Unit) = ChangeDialog(
    "$PAUSE ${space.name}?", PAUSE, ready = true, close,
    change = { spaces.change { pause(space.id, true, tree.revision) } },
) { Text(PAUSE_DETAIL) }

/** Asks for a higher amount in place of each one the budget has. A field nobody typed in follows the budget as it is now. */
@Composable
private fun RaiseDialog(spaces: SpacesModel, tree: SpaceTree, space: Space, close: () -> Unit) {
    var typedDollars by remember { mutableStateOf<String?>(null) }
    var typedTokens by remember { mutableStateOf<String?>(null) }
    val dollars = space.budget?.usd?.let { typedDollars ?: plainDollars(it) }
    val tokens = space.budget?.tokens?.let { typedTokens ?: count(it) }
    val raised = Budget(dollars?.let(::dollarsIn), tokens?.let(::tokensIn))
    val limits = raisedLimits(space, raised)
    val each = space.spent.per.each
    ChangeDialog(
        "Raise the budget of ${space.name}?", "Raise", ready = limits != null, close,
        change = { spaces.change { limit(space.id, limits!!, tree.revision) } },
    ) {
        Text("Spent so far: ${spendText(space)}.")
        if (dollars != null) ProblemField(
            "New budget in USD $each", dollars, { typedDollars = it }, NOT_DOLLARS.takeIf { raised.usd == null }, enabled = true, keyboard = KeyboardType.Decimal,
        )
        if (tokens != null) ProblemField(
            "New budget in tokens $each", tokens, { typedTokens = it }, NOT_TOKENS.takeIf { raised.tokens == null }, enabled = true, keyboard = KeyboardType.Number,
        )
    }
}
