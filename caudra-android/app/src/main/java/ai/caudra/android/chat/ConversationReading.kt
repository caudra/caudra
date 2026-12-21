package ai.caudra.android.chat

import ai.caudra.android.MAX_SESSIONS
import ai.caudra.android.key
import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import android.content.Context
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.core.content.edit

internal class ReadPositions(context: Context, server: Server) {
    private val marks = context.getSharedPreferences("read-positions.${server.id}", Context.MODE_PRIVATE)

    operator fun get(row: Session): String? = marks.getString(row.key, null)

    fun record(row: Session, key: String) {
        if (!key.startsWith("${Role.Agent.prefix}:")) return
        val keys = marks.all.keys
        marks.edit {
            if (row.key !in keys && keys.size >= MAX_SESSIONS) remove(keys.first())
            putString(row.key, key)
        }
    }

    fun forget() = marks.edit { clear() }
}

internal data class ReadingStart(val key: String, val label: String)
internal data class ReadingState(val ready: Boolean, val marker: ReadingStart?)

internal fun ChatState.readingStart(row: Session, lastRead: String?): ReadingStart? {
    val answer = resultKey(row) ?: return null
    val end = entries.indexOfLast { it.key == answer }
    val previous = if (lastRead == null) -1 else entries.indexOfLast { it.key == lastRead }
    if (previous == end) return null
    if (previous in 0 until end) return ReadingStart(entries[previous + 1].key, "New since your last visit")
    val prompt = entries.indexOfLast { it is Message && it.role == Role.User }
    return if (prompt in 0 until end) ReadingStart(entries[prompt + 1].key, "Latest turn") else ReadingStart(answer, "New reply")
}

@Composable
internal fun rememberReadingStart(state: ChatState, row: Session?, list: LazyListState, marks: ReadPositions?, searching: Boolean): ReadingState {
    var ready by rememberSaveable(state.sessionId) { mutableStateOf(false) }
    if (state.phase != Phase.Ready) return ReadingState(ready, null)
    val start = remember(state.sessionId) {
        if (ready || searching || row?.unseen != true || list.canScrollBackward) null else state.readingStart(row, marks?.get(row))
    }
    var dismissed by remember(start) { mutableStateOf(false) }
    val margin = with(LocalDensity.current) { READING_MARGIN.roundToPx() }
    LaunchedEffect(start, searching, state.running, state.sending) {
        if (state.running || state.sending) dismissed = true
        if (ready) return@LaunchedEffect
        try {
            if (start == null || searching || dismissed) return@LaunchedEffect
            val index = state.entries.indexOfFirst { it.key == start.key }
            if (index < 0) return@LaunchedEffect
            list.revealItem(start.key, state.entries.size - index, margin, animate = false, alignTop = true)
        } finally {
            ready = true
        }
    }
    return ReadingState(ready, start.takeUnless { dismissed })
}

@Composable
internal fun ReadingDivider(label: String) {
    val color = MaterialTheme.colorScheme.primary
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        HorizontalDivider(Modifier.weight(1f), color = color)
        Text(label, Modifier.semantics { heading() }, color = color, style = MaterialTheme.typography.labelLarge)
        HorizontalDivider(Modifier.weight(1f), color = color)
    }
}

@Composable
internal fun jumpLabel(list: LazyListState, state: ChatState): String? {
    if (!list.canScrollBackward || state.phase != Phase.Ready) return null
    val tail = state.entries.lastOrNull() ?: return null
    val anchor = remember(list) { tail.key }
    val length = remember(list) { (tail as? Message)?.text?.length }
    var working by remember(list) { mutableStateOf(state.running) }
    LaunchedEffect(state.running) { if (state.running) working = true }
    if (working && !state.running && !state.sending && tail is Message && tail.role == Role.Agent) return "Finished"
    if (tail.key == anchor) return if (length != null && tail is Message && tail.text.length > length) "New text" else null
    val index = state.entries.indexOfLast { it.key == anchor }
    return if (index < 0) null else "${state.entries.lastIndex - index} new"
}
