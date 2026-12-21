package ai.caudra.android.chat

import ai.caudra.android.workspace.Place
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay

private const val SEARCH_DELAY_MS = 150L

internal class ComposerField(
    val value: TextFieldValue, val focused: Boolean, val focusModifier: Modifier, val edit: (TextFieldValue) -> Unit,
)

@Composable
internal fun rememberComposerField(text: String, edit: (String) -> Unit): ComposerField {
    var focused by remember { mutableStateOf(false) }
    var local by remember { mutableStateOf(TextFieldValue(text, TextRange(text.length))) }
    val current = if (local.text == text) local else TextFieldValue(text, TextRange(text.length))
    if (current !== local) SideEffect { local = current }
    return ComposerField(current, focused, Modifier.onFocusChanged { focused = it.isFocused }) { next ->
        val previous = local.text
        local = next
        if (next.text != previous) edit(next.text)
    }
}

internal data class ComposerToken(val command: Boolean, val query: String, val start: Int, val end: Int) {
    fun complete(text: String, insert: String): TextFieldValue {
        val replacement = if (end == text.length) "$insert " else insert
        return TextFieldValue(text.replaceRange(start, end, replacement), TextRange(start + insert.length + 1))
    }
}

internal fun composerToken(value: TextFieldValue): ComposerToken? {
    if (!value.selection.collapsed) return null
    val text = value.text
    val cursor = value.selection.start
    var start = cursor
    while (start > 0 && !text[start - 1].isWhitespace()) start--
    if (start == cursor || text[start] !in "/@") return null
    var end = cursor
    while (end < text.length && !text[end].isWhitespace()) end++
    val command = text[start] == '/'
    if (command && (text.take(start).isNotBlank() || '/' in text.substring(start + 1, end))) return null
    if (text.getOrNull(start + 1) == '"') return null
    val composing = value.composition
    if (composing != null && (composing.min < start || composing.max > end)) return null
    return ComposerToken(command, text.substring(start + 1, cursor), start, end)
}

internal data class ComposerSuggestion(val label: String, val insert: String)

internal fun commandSuggestions(query: String, side: SideConversation): List<ComposerSuggestion> {
    if (!side.supported || side.busy) return emptyList()
    return buildList {
        add(ComposerSuggestion("/btw · Ask on the side", "/btw"))
        if (side.canCatchUp) add(ComposerSuggestion("/catchup · $SIDE_CATCH_UP", "/catchup"))
    }.filter { it.insert.startsWith("/$query", ignoreCase = true) }
}

internal fun fileSuggestion(path: String): ComposerSuggestion {
    val quoted = if (path.any { it.isWhitespace() || it == '"' }) "\"${path.replace("\"", "\\\"")}\"" else path
    return ComposerSuggestion(path, "@$quoted")
}

@Composable
private fun fileSuggestions(files: ComposerFiles, place: Place?, query: String): List<ComposerSuggestion> {
    var results by remember(files, place, query) { mutableStateOf(emptyList<ComposerSuggestion>()) }
    LaunchedEffect(files, place, query) {
        delay(SEARCH_DELAY_MS)
        results = try {
            files.find(place, query).map(::fileSuggestion)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            emptyList()
        }
    }
    return results
}

@Composable
internal fun ComposerSuggestions(field: ComposerField, state: ChatState, files: ComposerFiles?, side: SideConversation, attached: Boolean) {
    val token = composerToken(field.value) ?: return
    var dismissed by remember(token) { mutableStateOf(false) }
    if (dismissed) return
    val suggestions = when {
        token.command && state.sessionId != null && !attached -> commandSuggestions(token.query, side)
        !token.command && files != null && state.fresh == null -> fileSuggestions(files, state.place, token.query)
        else -> return
    }
    if (suggestions.isEmpty()) return
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        LazyRow(Modifier.weight(1f), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            items(suggestions) { item ->
                FilledTonalButton({ field.edit(token.complete(field.value.text, item.insert)) }) {
                    Text(item.label, Modifier.widthIn(max = 232.dp), maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                }
            }
        }
        IconButton({ dismissed = true }) { Icon(Icons.Rounded.Close, "Dismiss suggestions") }
    }
}
