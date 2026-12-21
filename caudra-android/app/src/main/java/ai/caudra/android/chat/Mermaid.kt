package ai.caudra.android.chat

import android.graphics.Bitmap
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Download
import androidx.compose.material.icons.rounded.Fullscreen
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import kotlin.math.roundToInt
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

private const val DEBOUNCE_MS = 140L
private const val DIAGRAM = "Mermaid diagram"
private const val EXPORT = "Export diagram as PNG"
private const val SOURCE = "Diagram source"
private const val COPY = "Copy source"

internal fun settledLines(text: String): String {
    val end = text.lastIndexOf('\n')
    return if (end > text.indexOf('\n')) text.substring(0, end) else ""
}

internal fun Color.hex() = "#" + toArgb().toUInt().toString(16).padStart(8, '0').takeLast(6)

@Composable
internal fun Mermaid(block: Block.Code, live: Boolean) {
    val diagrams = LocalDiagrams.current
    if (diagrams == null || block.text.length > DIAGRAM_LIMIT) {
        if (block.text.length > DIAGRAM_LIMIT) Text("This diagram is too large to preview.")
        CodeBlock(block, COPY)
        return
    }
    val theme = MaterialTheme.colorScheme
    val colors = remember(theme) {
        mapOf("bg" to theme.surface.hex(), "fg" to theme.onSurface.hex(), "muted" to theme.onSurfaceVariant.hex(),
            "line" to theme.onSurfaceVariant.hex(), "surface" to theme.surfaceContainer.hex(), "surface-alt" to theme.secondaryContainer.hex(),
            "border" to theme.outline.hex(), "accent" to theme.primary.hex(), "critical" to theme.error.hex())
    }
    val density = LocalDensity.current.density
    var width by remember { mutableIntStateOf(0) }
    val source = if (live) settledLines(block.text) else block.text
    val diagram = Diagram(source, width, colors)
    var preview by remember(diagrams, colors) { mutableStateOf<Pair<Diagram, ImageBitmap>?>(null) }
    var failed by remember(diagram, live) { mutableStateOf(false) }
    var attempt by remember { mutableIntStateOf(0) }
    var showSource by remember { mutableStateOf(false) }
    var viewing by remember { mutableStateOf<Pair<Diagram, ImageBitmap>?>(null) }
    LaunchedEffect(diagrams, diagram, live, attempt) {
        if (width == 0 || live && source.isBlank()) return@LaunchedEffect
        if (live) delay(DEBOUNCE_MS)
        val bitmap = diagrams.draw(diagram)
        if (bitmap != null) preview = diagram to bitmap
        else if (!live) {
            preview = null
            failed = true
        }
    }
    val shown = preview
    Surface(Modifier.fillMaxWidth().onSizeChanged { width = (it.width / density).roundToInt() },
        shape = RoundedCornerShape(16.dp), color = theme.surfaceContainerLow) {
        Column(Modifier.padding(8.dp)) {
            DisableSelection {
                if (shown != null) {
                    Box(Modifier.fillMaxWidth().heightIn(min = 80.dp, max = 320.dp)
                        .clickable(role = Role.Button, onClickLabel = "Open diagram") { viewing = shown }, contentAlignment = Alignment.Center) {
                        Image(shown.second, DIAGRAM, Modifier.aspectRatio(shown.second.width.toFloat() / shown.second.height))
                    }
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) {
                        TextButton({ showSource = !showSource }, Modifier.weight(1f, fill = false)) { Text(if (showSource) "Hide source" else SOURCE) }
                        ExportDiagram(diagrams, shown.first)
                        IconButton({ viewing = shown }) { Icon(Icons.Rounded.Fullscreen, "Full screen") }
                    }
                } else if (failed) {
                    Text("Couldn’t render this diagram. Its source is shown below.")
                    TextButton({ failed = false; attempt++ }) { Text("Retry") }
                } else if (!live) Text("Rendering diagram…", Modifier.padding(12.dp))
            }
            if (showSource || shown == null && (failed || live)) CodeBlock(block, COPY)
        }
    }
    viewing?.let { (request, thumbnail) ->
        ChatImage(DIAGRAM, { diagrams.draw(request.copy(large = true)) ?: thumbnail }, actions = {
            ExportDiagram(diagrams, request)
        }) { viewing = null }
    }
}

@Composable
private fun ExportDiagram(diagrams: Diagrams, diagram: Diagram) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var exporting by remember { mutableStateOf<Diagram?>(null) }
    val save = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("image/png")) { uri ->
        val request = exporting
        exporting = null
        if (uri != null && request != null) scope.launch {
            try {
                val image = requireNotNull(diagrams.draw(request.copy(large = true)))
                withContext(Dispatchers.IO) {
                    requireNotNull(context.contentResolver.openOutputStream(uri, "wt")).use {
                        check(image.asAndroidBitmap().compress(Bitmap.CompressFormat.PNG, 100, it))
                    }
                }
            } catch (error: CancellationException) {
                throw error
            } catch (_: Exception) {
                Toast.makeText(context, "Couldn’t export this diagram.", Toast.LENGTH_LONG).show()
            }
        }
    }
    IconButton({ exporting = diagram; save.launch("diagram.png") }, enabled = exporting == null) { Icon(Icons.Rounded.Download, EXPORT) }
}
