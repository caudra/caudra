package ai.caudra.android.files

import ai.caudra.android.chat.MAX_HIGHLIGHTS
import ai.caudra.android.review.isDark
import android.graphics.Paint
import android.graphics.Typeface
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.OutputTransformation
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.KeyboardArrowUp
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

private const val QUERY_LIMIT = 128
private const val ASYNC_FIND_SIZE = 32 * 1024
private val noMatches = intArrayOf()

@Composable
internal fun SourceEditor(open: OpenFile, lines: SourceLines, finding: Boolean, done: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val dark = colors.surface.isDark()
    val syntax = remember(lines, dark) { highlightSource(open.entry.name, lines.text, dark) }
    var query by remember(open.text, finding) { mutableStateOf("") }
    val needle = query
    val matches = when {
        needle.isEmpty() -> noMatches
        lines.text.length < ASYNC_FIND_SIZE -> remember(lines, needle) { matchOffsets(lines.text, needle) }
        else -> key(lines, needle) {
            produceState(noMatches) {
                value = withContext(Dispatchers.Default) { matchOffsets(lines.text, needle) }
            }.value
        }
    }
    var current by remember(matches) { mutableIntStateOf(0) }
    val hit = matches.getOrNull(current)
    val matchLength = query.length
    val transformation = remember(syntax, matches, current, colors) {
        OutputTransformation {
            if (!syntax.text.contentEquals(asCharSequence())) return@OutputTransformation
            syntax.spanStyles.forEach { addStyle(it.item, it.start, it.end) }
            val other = SpanStyle(color = colors.onTertiaryContainer, background = colors.tertiaryContainer)
            val active = SpanStyle(color = colors.onPrimary, background = colors.primary)
            val first = (current - MAX_HIGHLIGHTS / 2).coerceIn(0, maxOf(0, matches.size - MAX_HIGHLIGHTS))
            for (i in first until minOf(first + MAX_HIGHLIGHTS, matches.size)) {
                addStyle(if (i == current) active else other, matches[i], matches[i] + matchLength)
            }
        }
    }
    val scroll = open.scroll
    var layout by remember(open.text) { mutableStateOf<TextLayoutResult?>(null) }
    LaunchedEffect(hit, matchLength) {
        if (hit != null && lines.text.contentEquals(open.text.text)) open.text.edit { selection = TextRange(hit, hit + matchLength) }
    }
    LaunchedEffect(hit, layout, scroll.viewportSize) {
        val result = layout ?: return@LaunchedEffect
        if (hit != null && result.layoutInput.text.text == lines.text) {
            val top = result.getLineTop(result.getLineForOffset(hit))
            scroll.scrollTo((top.toInt() - scroll.viewportSize / 3).coerceAtLeast(0))
        }
    }
    Column(Modifier.fillMaxSize()) {
        if (finding) {
            val focus = remember { FocusRequester() }
            LaunchedEffect(focus) { focus.requestFocus() }
            Row(Modifier.padding(horizontal = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                OutlinedTextField(query, { query = it.take(QUERY_LIMIT) }, Modifier.weight(1f).focusRequester(focus), singleLine = true,
                    label = { Text("Find in file") }, supportingText = {
                        if (query.isNotEmpty()) Text(if (hit == null) "No matches" else "${current + 1} of ${matches.size}")
                    })
                IconButton({ current = if (current == 0) matches.lastIndex else current - 1 }, enabled = matches.size > 1) {
                    Icon(Icons.Rounded.KeyboardArrowUp, "Previous match")
                }
                IconButton({ current = (current + 1) % matches.size }, enabled = matches.size > 1) {
                    Icon(Icons.Rounded.KeyboardArrowDown, "Next match")
                }
                IconButton(done) { Icon(Icons.Rounded.Close, "Close find") }
            }
        }
        Row(Modifier.fillMaxSize().padding(top = 8.dp, end = 12.dp)) {
            val density = LocalDensity.current
            val fontSize = MaterialTheme.typography.labelMedium.fontSize
            val paint = remember(density, colors, fontSize) {
                Paint(Paint.ANTI_ALIAS_FLAG).apply {
                    typeface = Typeface.MONOSPACE
                    textSize = with(density) { fontSize.toPx() }
                    textAlign = Paint.Align.RIGHT
                }
            }
            val width = with(density) { paint.measureText(lines.lineCount.toString()).toDp() } + 24.dp
            Canvas(Modifier.width(maxOf(width, 44.dp)).fillMaxHeight().clipToBounds().pointerInput(lines, finding) {
                fun select(y: Float, extend: Boolean) {
                    val result = layout ?: return
                    val position = y + scroll.value
                    if (position >= result.size.height || result.layoutInput.text.text != lines.text) return
                    val number = lines.line(result.getLineStart(result.getLineForVerticalPosition(position)))
                    val anchor = if (extend) lines.line(open.text.selection.start) else number
                    open.text.edit { selection = lines.offsets(minOf(number, anchor)..maxOf(number, anchor)) }
                    if (finding) done()
                }
                detectTapGestures(onTap = { select(it.y, false) }, onLongPress = { select(it.y, true) })
            }) {
                val result = layout ?: return@Canvas
                val top = scroll.value.toFloat()
                val first = result.getLineForVerticalPosition(top)
                val last = result.getLineForVerticalPosition(top + size.height)
                val selection = lines.range(open.text.selection)
                for (row in first..last) {
                    val offset = result.getLineStart(row)
                    val number = lines.line(offset)
                    if (lines.firstOffset(number) != offset) continue
                    paint.color = if (number in selection) colors.primary.toArgb() else colors.onSurfaceVariant.toArgb()
                    drawContext.canvas.nativeCanvas.drawText(number.toString(), size.width - 12.dp.toPx(), result.getLineBaseline(row) - top, paint)
                }
            }
            BasicTextField(open.text, Modifier.weight(1f).fillMaxHeight(), scrollState = scroll,
                textStyle = MaterialTheme.typography.bodyMedium.copy(fontFamily = FontFamily.Monospace, color = colors.onSurface),
                keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.None, autoCorrectEnabled = false),
                outputTransformation = transformation, onTextLayout = { get -> layout = get() }, cursorBrush = SolidColor(colors.primary))
        }
    }
}
