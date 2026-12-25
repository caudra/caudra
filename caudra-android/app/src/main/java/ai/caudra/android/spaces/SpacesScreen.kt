package ai.caudra.android.spaces

import ai.caudra.android.computers.ComputerPage
import ai.caudra.android.computers.Pill
import ai.caudra.android.computers.PillTone
import ai.caudra.android.computers.gutter
import ai.caudra.android.review.Loading
import ai.caudra.android.review.Notice
import ai.caudra.android.review.Tone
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
import androidx.compose.material3.Text
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

internal const val SPACES = "Spaces"
private const val REFRESH = "Refresh spaces"
private const val READING = "Reading the spaces…"
private val indent = 16.dp

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun Spaces(spaces: SpacesModel, back: () -> Unit) {
    val scope = rememberCoroutineScope()
    val refresh: () -> Unit = { scope.launch { spaces.read() } }
    BackHandler(onBack = back)
    LaunchedEffect(spaces) { spaces.read() }
    ComputerPage(SPACES, back, actions = { IconButton(refresh, enabled = !spaces.reading) { Icon(Icons.Rounded.Refresh, REFRESH) } }) {
        PullToRefreshBox(spaces.reading, refresh, Modifier.fillMaxSize()) {
            LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = gutter)) {
                val tree = spaces.tree
                val problem = spaces.problem
                if (problem != null) item { Notice(problem, Modifier.padding(gutter), Tone.Danger, refresh) }
                else if (tree == null) item { Loading(READING) }
                if (tree != null) items(tree.spaces, { it.id }) { SpaceRow(it, pauseText(tree, it)) }
            }
        }
    }
}

@Composable
private fun SpaceRow(space: Space, pause: String?) {
    ListItem(
        headlineContent = { Text(space.name) },
        supportingContent = {
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(spendText(space))
                pause?.let { Pill(it, PillTone.Warn) }
            }
        },
        modifier = Modifier.padding(start = indent * space.depth),
    )
}
