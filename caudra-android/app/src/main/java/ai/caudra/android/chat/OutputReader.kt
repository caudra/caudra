package ai.caudra.android.chat

import android.text.format.Formatter
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

@Composable
internal fun OutputReader(title: String, ref: OutputRef, read: suspend (OutputRef) -> List<OutputSection>) {
    if (ref.bytes > MAX_OUTPUT_BYTES) {
        Text("This result exceeds 32 MiB. Open it on your computer.")
        return
    }
    var open by rememberSaveable(ref.handle) { mutableStateOf(false) }
    val size = Formatter.formatShortFileSize(LocalContext.current, ref.bytes.toLong())
    TextButton({ open = true }) { Text("Open output · $size") }
    if (!open) return
    FullScreenDialog({ open = false }) {
        var sections by remember(ref) { mutableStateOf<List<OutputSection>?>(null) }
        var failed by remember(ref) { mutableStateOf(false) }
        var attempt by remember { mutableIntStateOf(0) }
        LaunchedEffect(ref, attempt) {
            failed = false
            try {
                sections = read(ref)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                failed = true
            }
        }
        Column(Modifier.fillMaxSize().safeDrawingPadding().padding(horizontal = 16.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(title, Modifier.weight(1f), style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
                IconButton({ open = false }) { Icon(Icons.Rounded.Close, "Close output") }
            }
            val loaded = sections
            if (!loaded.isNullOrEmpty()) Sections(loaded)
            else Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                when {
                    failed -> Column(horizontalAlignment = Alignment.CenterHorizontally) {
                        Text("Couldn’t load the output. Check your connection and try again.")
                        TextButton({ attempt++ }) { Text("Retry loading") }
                    }
                    loaded != null -> Text("Open this type of result on your computer.")
                    else -> CircularProgressIndicator()
                }
            }
        }
    }
}

@Composable
private fun Sections(sections: List<OutputSection>) {
    var current by rememberSaveable { mutableIntStateOf(0) }
    val section = sections.getOrNull(current) ?: sections.first()
    val list = rememberLazyListState()
    val scope = rememberCoroutineScope()
    val palette = diffPalette()
    if (sections.size > 1) LazyRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        itemsIndexed(sections) { index, item ->
            FilterChip(selected = index == current, onClick = {
                current = index
                list.requestScrollToItem(0)
            }, label = { Text(item.name, maxLines = 1) })
        }
    }
    if (section.media != null) LazyColumn { item { ToolImagePreview(section.media) } }
    else if (section.chunks.isEmpty()) Text("No output")
    else {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            TextButton({ scope.launch { list.scrollToItem(0) } }, enabled = list.canScrollBackward) { Text("Start of output") }
            TextButton({ scope.launch { list.scrollToItem(section.chunks.size) } }, enabled = list.canScrollForward) { Text("End of output") }
        }
        SelectionContainer {
            LazyColumn(state = list, modifier = Modifier.fillMaxSize()) {
                items(section.chunks.size) { index ->
                    val chunk = section.chunks[index].removeSuffix("\n")
                    val style = MaterialTheme.typography.bodySmall
                    if (section.patch) Text(remember(chunk, palette) { patchText(chunk, palette) }, style = style, fontFamily = FontFamily.Monospace)
                    else if (section.shell) Text(shellText(visible(chunk), output = true), style = style, fontFamily = FontFamily.Monospace)
                    else Text(chunk, style = style, fontFamily = FontFamily.Monospace)
                }
                item { Spacer(Modifier.padding(8.dp)) }
            }
        }
    }
}
