package ai.caudra.android.chat

import androidx.compose.foundation.Image
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.Image
import androidx.compose.material.icons.rounded.PictureAsPdf
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.DpSize
import androidx.compose.ui.unit.dp

internal const val TEXT_PREVIEW_CHARS = 16 * 1024
private const val NAME_LIMIT = 128
private const val MARKDOWN_CHARS = "[]<>`/\\:\uFFFD"
private const val SENT_THUMBNAIL = 512
private const val NO_PREVIEW = "Preview unavailable"
private const val MORE_FILES = "More attachments aren’t shown here."
private val LONE_IMAGE = DpSize(208.dp, 160.dp)
private val IMAGE_TILE = DpSize(104.dp, 80.dp)

internal enum class FileKind(val label: String) { Image("Image"), Text("Text file"), Pdf("PDF"), Other("File") }

internal data class SentFile(
    val kind: FileKind, val name: String? = null, val media: ToolImage? = null, val text: String? = null,
    val shortened: Boolean = false, val pages: Int? = null,
) {
    val label get() = if (name == null || name.any { it in MARKDOWN_CHARS }) kind.label else "${kind.label}: $name"
    val previewable get() = media != null || text != null
}

internal data class SentContent(val text: String, val files: List<SentFile>, val more: Boolean)

internal fun fileName(name: String?): String? = name?.takeIf { it.length <= NAME_LIMIT && it.isNotBlank() && safeText(it) }

internal fun textFile(name: String?, text: String) =
    SentFile(FileKind.Text, fileName(name), text = cut(text, TEXT_PREVIEW_CHARS), shortened = text.length > TEXT_PREVIEW_CHARS)

internal fun Attachment.sentFile(): SentFile = when (mime) {
    TEXT_TYPE -> textFile(name, data)
    PDF_TYPE -> SentFile(FileKind.Pdf, fileName(name), inlinePdf(data))
    else -> SentFile(FileKind.Image, fileName(name), inlineImage(mime, data))
}

internal val FileKind.icon: ImageVector get() = when (this) {
    FileKind.Image -> Icons.Rounded.Image
    FileKind.Pdf -> Icons.Rounded.PictureAsPdf
    FileKind.Text, FileKind.Other -> Icons.Rounded.Description
}

@Composable
internal fun SentFiles(files: List<SentFile>, more: Boolean = false) {
    val images = LocalToolImages.current
    val tile = if (files.size == 1) LONE_IMAGE else IMAGE_TILE
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        files.forEachIndexed { index, file ->
            key(index, file.kind, file.media, images) {
                if (file.kind == FileKind.Image && file.media != null) SentImage(file, file.media, images, tile)
                else FileChip(file, images)
            }
        }
        if (more) Text(MORE_FILES, style = MaterialTheme.typography.bodySmall)
    }
}

@Composable
private fun SentImage(file: SentFile, media: ToolImage, images: ToolImages?, size: DpSize) {
    var attempt by remember { mutableIntStateOf(0) }
    var open by remember { mutableStateOf(false) }
    val name = file.name ?: file.kind.label
    val result = rememberImage("$attempt") { media.load(images, SENT_THUMBNAIL) }
    val bitmap = result?.getOrNull()
    val failed = result?.isFailure == true
    val action = if (failed) "Retry loading $name" else "Preview $name"
    Surface(Modifier.size(size), shape = RoundedCornerShape(16.dp), color = MaterialTheme.colorScheme.surfaceContainerHigh) {
        Box(Modifier.fillMaxSize().clickable(role = Role.Button) { if (failed) attempt++ else open = true }
            .semantics { contentDescription = action }, contentAlignment = Alignment.Center) {
            when {
                bitmap != null -> Image(bitmap, null, Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
                failed -> Text("Couldn’t load. Tap to retry.", Modifier.padding(8.dp), style = MaterialTheme.typography.bodySmall)
                else -> CircularProgressIndicator(Modifier.size(24.dp))
            }
        }
    }
    if (open) ChatImage(name, { media.load(images) }) { open = false }
}

@Composable
private fun FileChip(file: SentFile, images: ToolImages?) {
    var open by remember { mutableStateOf(false) }
    val pages = file.pages?.let { if (it == 1) "1 page" else "$it pages" }
    val detail = listOfNotNull(file.kind.label.takeIf { file.name != null }, pages, NO_PREVIEW.takeUnless { file.previewable })
    val tap = if (file.previewable) Modifier.clickable(role = Role.Button, onClickLabel = "Preview") { open = true } else Modifier
    Surface(shape = RoundedCornerShape(16.dp), color = MaterialTheme.colorScheme.surfaceContainerHigh) {
        Row(tap.heightIn(min = 48.dp).padding(horizontal = 12.dp, vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            Icon(file.kind.icon, null, Modifier.size(20.dp))
            Column(Modifier.padding(start = 8.dp).widthIn(max = 200.dp)) {
                Text(file.name ?: file.kind.label, style = MaterialTheme.typography.bodyMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                if (detail.isNotEmpty()) Text(detail.joinToString(" · "), style = MaterialTheme.typography.bodySmall)
            }
        }
    }
    if (!open) return
    val close = { open = false }
    val name = file.name ?: file.kind.label
    if (file.text != null) TextPreview(name, file.text, "Preview shortened.".takeIf { file.shortened }, close = close)
    else if (file.media != null) PdfPreview(name, { file.media.pdf(images) }, close)
}

@Composable
internal fun TextPreview(name: String, text: String, note: String?, detail: String? = null, close: () -> Unit) {
    AlertDialog(onDismissRequest = close, title = { Text(name, maxLines = 2, overflow = TextOverflow.Ellipsis) }, text = {
        Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            if (detail != null) Text(detail)
            Text(text)
            if (note != null) Text(note)
        }
    }, confirmButton = { TextButton(close) { Text("Close") } })
}
