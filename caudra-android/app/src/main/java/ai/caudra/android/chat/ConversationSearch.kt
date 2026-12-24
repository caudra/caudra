package ai.caudra.android.chat

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

private const val FIND = "Find in conversation"
private const val PREVIOUS = "Previous match"
private const val NEXT = "Next match"
private const val CLOSE = "Close find"
private const val NO_MATCHES = "0 matches"
private const val QUERY_LIMIT = 256
private const val LEADING_CONTEXT = 18
private const val TRAILING_CONTEXT = 64
private val whitespace = Regex("\\s+")

internal data class ConversationMatch(
    val key: String,
    val previous: String,
    val next: String,
    val position: Int,
    val count: Int,
    val label: String,
    val before: String,
    val match: String,
    val after: String,
)

internal fun findInConversation(entries: List<Entry>, query: String, selected: String?): ConversationMatch? {
    val needle = query.trim().ifEmpty { return null }
    var first: String? = null
    var last: String? = null
    var previous: String? = null
    var next: String? = null
    var current: Entry? = null
    var source = ""
    var start = 0
    var position = 0
    var count = 0
    for (entry in entries) {
        var text = when (entry) {
            is Message -> entry.text
            is ToolCall -> entry.summary().headline
            is Notices -> entry.text
            is Compaction -> continue
        }
        var offset = text.indexOf(needle, ignoreCase = true)
        if (offset < 0 && entry is ToolCall) {
            text = entry.output ?: continue
            offset = text.indexOf(needle, ignoreCase = true)
        }
        if (offset < 0) continue
        count++
        if (first == null) first = entry.key
        if (current == null || entry.key == selected) {
            current = entry
            source = text
            start = offset
            position = count
            previous = last
            next = null
        } else if (next == null) next = entry.key
        last = entry.key
    }
    val label = when (current) {
        null, is Compaction -> return null
        is Message -> when (current.role) {
            Role.User -> "You"
            Role.Agent -> "Agent"
            Role.Thought -> "Thinking"
        }
        is Notices -> "Notice"
        is ToolCall -> if (source == current.output) "Tool output" else "Tool"
    }
    val end = start + needle.length
    val left = (start - LEADING_CONTEXT).coerceAtLeast(0)
    val right = (end + TRAILING_CONTEXT).coerceAtMost(source.length)
    val before = source.substring(left, start).trimStart { it.isLowSurrogate() }.replace(whitespace, " ")
    val after = source.substring(end, right).trimEnd { it.isHighSurrogate() }.replace(whitespace, " ")
    return ConversationMatch(
        current.key, previous ?: last ?: current.key, next ?: first ?: current.key, position, count, label,
        if (left > 0) "…$before" else before,
        source.substring(start, end),
        if (right < source.length) "$after…" else after,
    )
}

@Composable
internal fun EarlierMessages(history: History, earlier: () -> Unit, searching: Boolean = false) {
    TextButton(earlier, enabled = !history.loading) {
        Text(when {
            history.loading -> "Loading earlier messages…"
            history.failed -> "Retry loading earlier messages"
            searching -> "Search earlier messages"
            else -> "Load earlier messages"
        })
    }
}

private class Visit(val key: String)

@Composable
internal fun ConversationSearch(state: ChatState, find: ConversationFind, list: LazyListState, close: () -> Unit, earlier: () -> Unit) {
    val focus = remember { FocusRequester() }
    var query by remember { mutableStateOf("") }
    var selected by remember(query) { mutableStateOf<String?>(null) }
    var result by remember(query) { mutableStateOf<ConversationMatch?>(null) }
    var searched by remember(query) { mutableStateOf<List<Entry>?>(null) }
    var visit by remember { mutableStateOf<Visit?>(null) }
    val latest by rememberUpdatedState(state.entries)
    val animate by rememberUpdatedState(systemMotion())
    val margin = with(LocalDensity.current) { READING_MARGIN.roundToPx() }
    BackHandler(onBack = close)
    LaunchedEffect(focus) { focus.requestFocus() }
    DisposableEffect(find) { onDispose(find::clear) }
    LaunchedEffect(query, selected) {
        val needle = query.trim().ifEmpty {
            find.clear()
            return@LaunchedEffect
        }
        snapshotFlow { latest }.collect { rows ->
            val key = selected ?: result?.key
            val found = withContext(Dispatchers.Default) { findInConversation(rows, needle, key) }
            find.show(found?.key, needle)
            if (found != null && found.key != result?.key) visit = Visit(found.key)
            result = found
            searched = rows
            if (selected != null && selected != found?.key) selected = null
        }
    }
    LaunchedEffect(visit) {
        val key = visit?.key ?: return@LaunchedEffect
        val rows = latest
        val index = rows.indexOfFirst { it.key == key }
        if (index >= 0) list.revealMatch(key, rows.size - index, find, margin, animate)
    }
    val hit = result
    val history = state.history
    val noMatches = hit == null && searched == state.entries && history?.loading != true
    fun step(key: String?) {
        if (key == null) return
        if (key == hit?.key) visit = Visit(key) else selected = key
    }
    val colors = MaterialTheme.colorScheme
    Column(Modifier.fillMaxWidth().padding(start = 16.dp, end = 4.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            BasicTextField(
                value = query,
                onValueChange = { if (it.length <= QUERY_LIMIT) query = it },
                modifier = Modifier.weight(1f).focusRequester(focus).semantics { contentDescription = FIND },
                textStyle = MaterialTheme.typography.bodyMedium.copy(color = colors.onSurface),
                cursorBrush = SolidColor(colors.primary),
                singleLine = true,
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                keyboardActions = KeyboardActions(onSearch = { step(hit?.next) }),
                decorationBox = { input ->
                    Box(Modifier.fillMaxWidth().padding(vertical = 12.dp)) {
                        if (query.isEmpty()) Text(
                            FIND, style = MaterialTheme.typography.bodyMedium, color = colors.onSurfaceVariant,
                            maxLines = 1, overflow = TextOverflow.Ellipsis,
                        )
                        input()
                    }
                },
            )
            if (hit != null || noMatches && history == null) Text(
                if (hit != null) "${hit.position}/${hit.count}" else NO_MATCHES,
                Modifier.padding(start = 4.dp).semantics { liveRegion = LiveRegionMode.Polite },
                style = MaterialTheme.typography.labelSmall,
                color = colors.onSurfaceVariant,
            )
            IconButton({ step(hit?.previous) }, enabled = hit != null) { Icon(Icons.Rounded.ExpandLess, PREVIOUS) }
            IconButton({ step(hit?.next) }, enabled = hit != null) { Icon(Icons.Rounded.ExpandMore, NEXT) }
            IconButton(close) { Icon(Icons.Rounded.Close, CLOSE) }
        }
        if (hit != null) Text(
            buildAnnotatedString {
                append("${hit.label}: ${hit.before}")
                withStyle(SpanStyle(color = colors.onPrimaryContainer, background = colors.primaryContainer)) { append(hit.match) }
                append(hit.after)
            },
            Modifier.padding(end = 12.dp, bottom = 8.dp),
            style = MaterialTheme.typography.bodySmall,
            color = colors.onSurfaceVariant,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
        )
        if (history != null) {
            if (noMatches) Text(
                "No matches in loaded messages",
                Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant,
            )
            if (state.phase == Phase.Ready) EarlierMessages(history, earlier, searching = query.isNotBlank())
        }
    }
}
