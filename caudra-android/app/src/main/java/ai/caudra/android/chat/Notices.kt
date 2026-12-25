package ai.caudra.android.chat

import ai.caudra.android.spaces.AllowInSpace
import ai.caudra.android.spaces.SpaceBlock
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckCircleOutline
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.Info
import androidx.compose.material.icons.rounded.Layers
import androidx.compose.material.icons.rounded.SmartToy
import androidx.compose.material.icons.rounded.Visibility
import androidx.compose.material.icons.rounded.WarningAmber
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role as SemanticsRole
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

internal const val NOTICE = "notice"
private const val MAX_TITLE = 48
private val framing = Regex("</?system-reminder>")
private val headingMarks = Regex("^#+\\s*")
private val INDENT = 26.dp

internal enum class NoticeTone {
    Info, Success, Warning, Error, Autopilot;

    companion object {
        fun of(wire: String?): NoticeTone = entries.find { it.name.equals(wire, ignoreCase = true) } ?: Info
    }
}

/** What the session says about itself. An [observation] is what the harness wrote for the agent to read. */
internal data class SystemNotice(
    val text: String, val tone: NoticeTone = NoticeTone.Info, val observation: Boolean = false, val refusal: SpaceBlock? = null,
) {
    val quiet get() = observation && tone == NoticeTone.Info
}

internal data class Notices(override val key: String, val items: List<SystemNotice>) : Entry {
    val text get() = items.joinToString("\n") { readable(it.text) }
}

internal fun List<Entry>.stacked(): List<Entry> {
    val rows = ArrayList<Entry>(size)
    for (entry in this) {
        val last = rows.lastOrNull()
        if (entry is Notices && last is Notices && (entry.items + last.items).all { it.quiet }) rows[rows.lastIndex] = Notices(last.key, last.items + entry.items)
        else rows += entry
    }
    return rows
}

private fun readable(text: String): String = text.lineSequence().filterNot { framing.matches(it.trim()) }.joinToString("\n").trim()

/** The first line of a notice, and the rest without the heading that says the same again. */
internal fun noticeParts(text: String): Pair<String, String> {
    val shown = readable(text)
    val title = heading(shown)
    val body = shown.substringAfter('\n', "").trim()
    return title to if (heading(body) == title) body.substringAfter('\n', "").trim() else body
}

private fun heading(text: String) = text.substringBefore('\n').replace(headingMarks, "").trim()

@Composable
internal fun NoticeRow(entry: Notices, modifier: Modifier = Modifier) {
    val only = entry.items.singleOrNull()
    if (only != null) return SingleNotice(only, modifier)
    var open by rememberSaveable { mutableStateOf(false) }
    val found = LocalFindHighlight.current != null
    val shown = open || found
    StickyCard(shown, MaterialTheme.colorScheme.background, modifier.fillMaxWidth(), title = { fold ->
        val count = "${entry.items.size} notices"
        val titles = remember(entry) { entry.items.joinToString { noticeParts(it.text).first } }
        NoticeLine(Icons.Rounded.Layers, MaterialTheme.colorScheme.onSurfaceVariant, if (shown) count else "$count · $titles", shown) {
            if (shown && !found) fold()
            open = !shown
        }
    }) { Column(Modifier.padding(start = 12.dp)) { entry.items.forEach { SingleNotice(it) } } }
}

@Composable
private fun SingleNotice(notice: SystemNotice, modifier: Modifier = Modifier) {
    val colors = MaterialTheme.colorScheme
    val tint = when (notice.tone) {
        NoticeTone.Error -> colors.error
        NoticeTone.Warning -> warningColor()
        NoticeTone.Success, NoticeTone.Autopilot -> colors.primary
        NoticeTone.Info -> colors.onSurfaceVariant
    }
    val icon = when (notice.tone) {
        NoticeTone.Info -> if (notice.observation) Icons.Rounded.Visibility else Icons.Rounded.Info
        NoticeTone.Success -> Icons.Rounded.CheckCircleOutline
        NoticeTone.Warning -> Icons.Rounded.WarningAmber
        NoticeTone.Error -> Icons.Rounded.ErrorOutline
        NoticeTone.Autopilot -> Icons.Rounded.SmartToy
    }
    if (!notice.observation) {
        Row(modifier.fillMaxWidth().padding(vertical = 6.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Icon(icon, null, Modifier.size(18.dp), tint = tint)
            Column {
                NoticeText(readable(notice.text), if (notice.tone == NoticeTone.Error) colors.error else colors.onSurfaceVariant)
                notice.refusal?.let { AllowInSpace(it) }
            }
        }
        return
    }
    val (title, body) = remember(notice) { noticeParts(notice.text) }
    var open by rememberSaveable { mutableStateOf(false) }
    val found = LocalFindHighlight.current != null
    val shown = open || found
    StickyCard(shown && body.isNotEmpty(), colors.background, modifier.fillMaxWidth(), title = { fold ->
        NoticeLine(icon, tint, title, shown.takeIf { body.isNotEmpty() || title.length > MAX_TITLE }) {
            if (shown && !found) fold()
            open = !shown
        }
    }) { NoticeText(body, colors.onSurfaceVariant, Modifier.padding(start = INDENT, bottom = 8.dp)) }
}

/** One line of a notice, which a tap opens where [open] says whether it is. */
@Composable
private fun NoticeLine(icon: ImageVector, tint: Color, title: String, open: Boolean?, toggle: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val action = if (open == null) Modifier else Modifier.clip(RoundedCornerShape(12.dp))
        .semantics { stateDescription = if (open) "Expanded" else "Collapsed" }.clickable(role = SemanticsRole.Button, onClick = toggle)
    Row(action.fillMaxWidth().heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Icon(icon, null, Modifier.size(18.dp), tint = tint)
        val found = highlighted(AnnotatedString(title))
        Text(found?.text ?: AnnotatedString(title), Modifier.weight(1f, fill = false).then(found?.modifier ?: Modifier), style = MaterialTheme.typography.labelLarge,
            color = colors.onSurfaceVariant, maxLines = if (open == false) 1 else Int.MAX_VALUE, overflow = TextOverflow.Ellipsis, onTextLayout = found?.measure ?: {})
        if (open != null) Icon(if (open) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore, null, Modifier.size(18.dp), tint = colors.onSurfaceVariant)
    }
}

@Composable
private fun NoticeText(text: String, color: Color, modifier: Modifier = Modifier) {
    val found = highlighted(AnnotatedString(text))
    SelectionContainer(modifier) {
        Text(found?.text ?: AnnotatedString(text), found?.modifier ?: Modifier, style = MaterialTheme.typography.bodySmall, color = color, onTextLayout = found?.measure ?: {})
    }
}
