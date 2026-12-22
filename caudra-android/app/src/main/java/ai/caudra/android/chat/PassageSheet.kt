package ai.caudra.android.chat

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.EditNote
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import java.util.Locale

private const val TITLE = "Review passages"
private const val SEND = "Send to composer"
private const val DISCARD = "Discard notes"
private const val DISCARD_TITLE = "Discard all notes?"
private const val DISCARD_TEXT = "This removes all pending notes. You cannot undo it."
private const val EXTEND = "Extend selection"
private const val ADD = "Add note"
private const val ADD_ANOTHER = "Add another note"
private const val EDIT = "Edit note"
private const val SAVE = "Save"
private const val CANCEL = "Cancel"
private const val DELETE = "Delete note"
private const val NOTE = "Note"
private const val NOTE_HINT = "What should change?"
private const val PICK_HINT = "Tap a line, then turn on Extend selection to include more lines."
private const val EXTEND_HINT = "Tap the other end of the passage."
private const val NO_TEXT = "No text is loaded for this passage."
private const val NO_NOTES = "No pending notes."
private const val HAS_NOTE = ", has note"
private const val BLANK_LINE = "blank"
private const val MAX_TEXT = 16_384
private const val QUOTE_PREVIEW_LINES = 3
private val MAX_TEXT_SHOWN = "%,d".format(Locale.ROOT, MAX_TEXT)
private val FULL_NOTES = "You can keep up to $MAX_NOTES notes. Move them to the composer or delete one to add more."
private val LONG_QUOTE = "Select fewer lines. A note can quote up to $MAX_TEXT_SHOWN characters."

private fun rangeLabel(first: Int, last: Int): String = if (first == last) "Line ${first + 1}" else "Lines ${first + 1}–${last + 1}"

private fun noteLabel(note: PassageNote): String = "${note.label} · ${rangeLabel(note.first, note.last)}"

internal fun noteCount(count: Int): String = "$count pending ${if (count == 1) "note" else "notes"}"

private fun tooLong(length: Int): String = "${"%,d".format(Locale.ROOT, length)} of $MAX_TEXT_SHOWN characters. Shorten the note to save it."

private fun markedLines(notes: List<PassageNote>, source: PassageSource, lines: List<String>): Set<Int> =
    notes.filter { it.sourceKey == source.key && it.label == source.label && it.first in 0..it.last && it.last < lines.size }
        .filter { it.quote == lines.subList(it.first, it.last + 1).joinToString("\n") }
        .flatMapTo(HashSet()) { it.first..it.last }

private class NoteDraft(val index: Int?, val note: PassageNote)

private class LineSelection {
    var anchor by mutableIntStateOf(0)
    var cursor by mutableIntStateOf(0)
    var extending by mutableStateOf(false)
    val first get() = minOf(anchor, cursor)
    val last get() = maxOf(anchor, cursor)

    fun tap(index: Int) {
        if (!extending) anchor = index
        cursor = index
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun PassageSheet(sources: List<PassageSource>, notes: List<PassageNote>, update: (List<PassageNote>) -> Unit, compose: () -> Unit, close: () -> Unit) {
    var chosen by remember { mutableIntStateOf(0) }
    var listing by remember { mutableStateOf(sources.isEmpty()) }
    var draft by remember { mutableStateOf<NoteDraft?>(null) }
    var confirming by remember { mutableStateOf(false) }
    val source = sources.getOrNull(chosen)
    val selection = remember(chosen, source?.text) { LineSelection() }
    val state = rememberModalBottomSheetState(skipPartiallyExpanded = true, confirmValueChange = { it != SheetValue.Hidden || draft == null })
    ModalBottomSheet(onDismissRequest = close, sheetState = state) {
        BackHandler(draft != null) { draft = null }
        Column(Modifier.fillMaxWidth().imePadding()) {
            val editing = draft
            when {
                editing != null -> Editor(editing.note, editing.index != null, cancel = { draft = null },
                    remove = {
                        val rest = notes.filterIndexed { index, _ -> index != editing.index }
                        update(rest)
                        draft = null
                        if (rest.isEmpty() && sources.isEmpty()) close()
                    },
                    save = { note ->
                        val index = editing.index
                        val replacing = index != null && index in notes.indices
                        update(if (replacing) notes.mapIndexed { at, old -> if (at == index) note else old } else notes + note)
                        draft = null
                        listing = true
                    })
                listing || source == null -> Notes(notes, source != null, { draft = NoteDraft(it, notes[it]) }, { listing = false }, { confirming = true }, compose)
                else -> Passage(sources, chosen, { chosen = it }, selection, notes, { listing = true }) { draft = NoteDraft(null, it) }
            }
        }
        if (confirming) AlertDialog(
            onDismissRequest = { confirming = false },
            title = { Text(DISCARD_TITLE) },
            text = { Text(DISCARD_TEXT) },
            confirmButton = {
                val colors = MaterialTheme.colorScheme
                Button({
                    confirming = false
                    update(emptyList())
                    close()
                }, colors = ButtonDefaults.buttonColors(containerColor = colors.error, contentColor = colors.onError)) { Text(DISCARD) }
            },
            dismissButton = { TextButton({ confirming = false }) { Text(CANCEL) } },
        )
    }
}

@Composable
private fun Header(title: String, trailing: @Composable () -> Unit = {}) {
    Row(Modifier.fillMaxWidth().padding(start = 20.dp, end = 12.dp, bottom = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(title, Modifier.weight(1f).semantics { heading() }, style = MaterialTheme.typography.titleLarge)
        trailing()
    }
}

@Composable
private fun Hint(text: String) {
    Text(text, Modifier.padding(horizontal = 20.dp, vertical = 4.dp), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

internal fun Modifier.quoteBar(color: Color): Modifier =
    drawBehind { drawRect(color, size = Size(2.dp.toPx(), size.height)) }.padding(start = 10.dp)

@Composable
private fun ColumnScope.Passage(
    sources: List<PassageSource>,
    chosen: Int,
    choose: (Int) -> Unit,
    selection: LineSelection,
    notes: List<PassageNote>,
    showNotes: () -> Unit,
    add: (PassageNote) -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val source = sources[chosen]
    val lines = remember(source.text) { passageLines(source.text) }
    val marked = remember(notes, source, lines) { markedLines(notes, source, lines) }
    val quote = if (lines.isEmpty()) "" else lines.subList(selection.first, selection.last + 1).joinToString("\n")
    val problem = when {
        notes.size >= MAX_NOTES -> FULL_NOTES
        quote.length > MAX_TEXT -> LONG_QUOTE
        else -> null
    }
    LazyColumn(Modifier.fillMaxWidth().weight(1f, fill = false), contentPadding = PaddingValues(vertical = 8.dp)) {
        item {
            Header(TITLE) {
                if (notes.isNotEmpty()) TextButton(showNotes) {
                    Icon(Icons.Rounded.EditNote, null, Modifier.size(18.dp))
                    Text(noteCount(notes.size), Modifier.padding(start = 6.dp))
                }
            }
            if (sources.size > 1) {
                Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = 20.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    sources.forEachIndexed { index, entry -> FilterChip(index == chosen, { choose(index) }, { Text(entry.label) }) }
                }
            } else {
                Text(source.label, Modifier.padding(horizontal = 20.dp), style = MaterialTheme.typography.labelLarge, color = colors.onSurfaceVariant)
            }
            if (lines.size > 1) Hint(if (selection.extending) EXTEND_HINT else PICK_HINT)
        }
        if (lines.isEmpty()) item { Hint(NO_TEXT) }
        itemsIndexed(lines) { index, line ->
            val selected = index in selection.first..selection.last
            val noted = index in marked
            Row(
                Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp)
                    .background(if (selected) colors.secondaryContainer else Color.Transparent)
                    .selectable(selected) { selection.tap(index) }
                    .semantics { contentDescription = "Line ${index + 1}, ${line.ifBlank { BLANK_LINE }}${if (noted) HAS_NOTE else ""}" }
                    .padding(horizontal = 20.dp, vertical = 8.dp),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Text("${index + 1}", Modifier.widthIn(min = 28.dp), textAlign = TextAlign.End, fontFamily = FontFamily.Monospace,
                    style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
                Text(line, Modifier.weight(1f), fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodyMedium,
                    color = if (selected) colors.onSecondaryContainer else colors.onSurface)
                if (noted) Icon(Icons.Rounded.EditNote, null, Modifier.size(18.dp), tint = colors.primary)
            }
        }
    }
    HorizontalDivider()
    Column(Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        problem?.let { Text(it, Modifier.semantics { liveRegion = LiveRegionMode.Polite }, style = MaterialTheme.typography.bodySmall, color = colors.error) }
        FlowRow(itemVerticalAlignment = Alignment.CenterVertically) {
            if (lines.isEmpty()) Spacer(Modifier.weight(1f))
            else Text(rangeLabel(selection.first, selection.last), Modifier.weight(1f).semantics { liveRegion = LiveRegionMode.Polite },
                style = MaterialTheme.typography.labelLarge, color = colors.onSurfaceVariant)
            if (lines.size > 1) Row(
                Modifier
                    .clip(RoundedCornerShape(12.dp))
                    .toggleable(selection.extending, role = Role.Checkbox) { selection.extending = it }
                    .heightIn(min = 48.dp)
                    .padding(end = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Checkbox(selection.extending, null, Modifier.padding(horizontal = 12.dp))
                Text(EXTEND, style = MaterialTheme.typography.bodyMedium)
            }
        }
        Button({
            selection.extending = false
            add(PassageNote(source.label, quote, "", selection.first, selection.last, source.key))
        }, Modifier.fillMaxWidth(), enabled = quote.isNotBlank() && problem == null) { Text(ADD) }
    }
}

@Composable
private fun ColumnScope.Notes(
    notes: List<PassageNote>,
    canAdd: Boolean,
    edit: (Int) -> Unit,
    addAnother: () -> Unit,
    discard: () -> Unit,
    compose: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    Header(TITLE)
    LazyColumn(Modifier.fillMaxWidth().weight(1f, fill = false), contentPadding = PaddingValues(horizontal = 20.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp)) {
        item {
            Text(if (notes.isEmpty()) NO_NOTES else noteCount(notes.size), Modifier.semantics { heading() },
                style = MaterialTheme.typography.titleSmall, color = colors.onSurfaceVariant)
        }
        itemsIndexed(notes) { index, note ->
            Column(
                Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(16.dp))
                    .background(colors.surfaceContainerHigh)
                    .clickable(onClickLabel = EDIT, role = Role.Button) { edit(index) }
                    .padding(14.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(noteLabel(note), Modifier.weight(1f), style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant)
                    Icon(Icons.Rounded.Edit, null, Modifier.size(18.dp), tint = colors.onSurfaceVariant)
                }
                Text(note.quote, Modifier.quoteBar(colors.outlineVariant), maxLines = QUOTE_PREVIEW_LINES, overflow = TextOverflow.Ellipsis,
                    fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
                Text(note.comment, style = MaterialTheme.typography.bodyLarge)
            }
        }
        if (canAdd) item {
            OutlinedButton(addAnother, Modifier.fillMaxWidth(), enabled = notes.size < MAX_NOTES) { Text(ADD_ANOTHER) }
            if (notes.size >= MAX_NOTES) Text(FULL_NOTES, Modifier.padding(top = 4.dp), style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
        }
    }
    HorizontalDivider()
    FlowRow(Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 12.dp), horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End)) {
        TextButton(discard, enabled = notes.isNotEmpty(), colors = ButtonDefaults.textButtonColors(contentColor = colors.error)) { Text(DISCARD) }
        Button(compose, enabled = notes.isNotEmpty()) { Text(SEND) }
    }
}

@Composable
private fun Editor(note: PassageNote, existing: Boolean, cancel: () -> Unit, remove: () -> Unit, save: (PassageNote) -> Unit) {
    val colors = MaterialTheme.colorScheme
    var comment by remember(note) { mutableStateOf(note.comment) }
    val trimmed = comment.trim()
    val over = trimmed.length > MAX_TEXT
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    Column(Modifier.fillMaxWidth().padding(bottom = 12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Column(Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Header(noteLabel(note)) {
                if (existing) IconButton(remove) { Icon(Icons.Rounded.DeleteOutline, DELETE, tint = colors.error) }
            }
            Box(Modifier.padding(horizontal = 20.dp).quoteBar(colors.primary).heightIn(max = 160.dp).verticalScroll(rememberScrollState())) {
                Text(note.quote, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
            }
            OutlinedTextField(
                comment,
                { comment = it },
                Modifier.fillMaxWidth().padding(horizontal = 20.dp).focusRequester(focus),
                label = { Text(NOTE) },
                placeholder = { Text(NOTE_HINT) },
                isError = over,
                supportingText = if (over) ({ Text(tooLong(trimmed.length)) }) else null,
                keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
                minLines = 3,
                maxLines = 6,
            )
        }
        Row(Modifier.fillMaxWidth().padding(horizontal = 20.dp), horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End)) {
            TextButton(cancel) { Text(CANCEL) }
            Button({ save(note.copy(comment = trimmed)) }, enabled = trimmed.isNotEmpty() && !over) { Text(SAVE) }
        }
    }
}
