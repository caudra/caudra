package ai.caudra.android.workspace

import ai.caudra.android.chat.previewText
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.CheckCircleOutline
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

@Composable
internal fun BoardLanes(
    route: QueueRoute, board: QueueBoard, api: QueueApi, busy: Boolean, launched: (QueueItem) -> Boolean,
    open: (QueueItem, Boolean) -> Unit, update: (QueueBoard) -> Unit,
) {
    val lanes = board.lanes
    val pager = rememberPagerState(initialPage = lanes.indexOfFirst { it.id == route.lane }.coerceAtLeast(0)) { lanes.size }
    val tabs = rememberLazyListState()
    val scope = rememberCoroutineScope()
    var reveal by remember { mutableStateOf<BoardCard?>(null) }
    val selected = pager.settledPage.coerceIn(lanes.indices)
    LaunchedEffect(lanes, selected) {
        route.lane = lanes[selected].id
        val visible = tabs.layoutInfo.visibleItemsInfo.firstOrNull { it.index == selected }
        if (visible == null || visible.offset < 0 || visible.offset + visible.size > tabs.layoutInfo.viewportEndOffset) {
            tabs.animateScrollToItem(selected)
        }
    }
    LazyRow(state = tabs, contentPadding = PaddingValues(horizontal = 16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        itemsIndexed(lanes, key = { _, lane -> lane.id }) { index, lane ->
            FilterChip(selected == index, { scope.launch { pager.animateScrollToPage(index) } },
                label = { Text(lane.name, Modifier.widthIn(max = 200.dp), maxLines = 1, overflow = TextOverflow.Ellipsis) },
                leadingIcon = if (lane.done) ({ Icon(Icons.Rounded.CheckCircleOutline, "Done lane", Modifier.size(18.dp)) }) else null)
        }
    }
    HorizontalPager(pager, Modifier.fillMaxSize().padding(vertical = 8.dp), key = { lanes[it].id }, pageSpacing = 10.dp,
        contentPadding = PaddingValues(horizontal = if (lanes.size == 1) 16.dp else 32.dp)) { index ->
        val lane = lanes[index]
        val cards = board.inLane(lane.id)
        val list = rememberLazyListState()
        val colors = MaterialTheme.colorScheme
        LaunchedEffect(reveal, selected) {
            val target = reveal ?: return@LaunchedEffect
            if (index == selected && target.lane == lane.id) {
                val position = cards.indexOfFirst { it.id == target.id }
                if (position >= 0 && list.layoutInfo.visibleItemsInfo.none { it.index == position }) {
                    list.requestScrollToItem(position)
                }
                reveal = null
            }
        }
        Surface(Modifier.fillMaxSize().testTag("lane:${lane.id}"), shape = MaterialTheme.shapes.extraLarge, color = colors.surfaceContainer) {
            Column {
                Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 4.dp, top = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(lane.name, Modifier.weight(1f).semantics { heading() }, style = MaterialTheme.typography.titleMedium,
                        maxLines = 2, overflow = TextOverflow.Ellipsis)
                    Text(cards.size.toString(), Modifier.padding(horizontal = 8.dp), style = MaterialTheme.typography.labelLarge)
                    IconButton({ route.card = CardPanel(lane, null) }, enabled = !busy) {
                        Icon(Icons.Rounded.Add, "Add card to ${lane.name}", tint = colors.primary)
                    }
                }
                LazyColumn(state = list, modifier = Modifier.fillMaxSize(), contentPadding = PaddingValues(10.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    if (cards.isEmpty()) item { Text("No cards yet", Modifier.padding(12.dp), color = colors.onSurfaceVariant) }
                    items(cards, key = { it.id }) { card ->
                        Surface({ route.card = CardPanel(lane, card) }, Modifier.fillMaxWidth(), enabled = !busy,
                            color = colors.surface, shape = MaterialTheme.shapes.large) {
                            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                Text(card.title, style = MaterialTheme.typography.titleMedium, maxLines = 3, overflow = TextOverflow.Ellipsis)
                                if (card.description.isNotBlank()) Text(previewText(card.description), style = MaterialTheme.typography.bodyMedium,
                                    maxLines = 3, overflow = TextOverflow.Ellipsis, color = colors.onSurfaceVariant)
                                if (card.labels.isNotEmpty()) Text(card.labels.joinToString(" · "), color = colors.primary,
                                    style = MaterialTheme.typography.labelMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                            }
                        }
                    }
                }
            }
        }
    }
    route.card?.let { panel ->
        CardSheet(panel, route.place, board, api, launched, close = { route.card = null }, start = { item, fresh ->
            route.card = null
            open(item, fresh)
        }) { changed, target ->
            update(changed)
            if (target != null) {
                val page = changed.lanes.indexOfFirst { it.id == target.lane }
                reveal = target
                if (page >= 0) pager.requestScrollToPage(page)
            }
        }
    }
}
