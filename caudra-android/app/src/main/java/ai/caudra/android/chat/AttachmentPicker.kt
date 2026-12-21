package ai.caudra.android.chat

import android.content.ActivityNotFoundException
import android.text.format.Formatter
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.AttachFile
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.Image
import androidx.compose.material.icons.rounded.PictureAsPdf
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject

internal const val UNSUPPORTED_ATTACHMENT = "This computer can’t accept one of these files. Remove it to send the message."
private const val PREVIEW_LIMIT = 4096

internal data class AttachmentSupport(val images: Boolean = false, val text: Boolean = false, val pdf: Boolean = false) {
    val types get() = buildList {
        if (images) addAll(IMAGE_TYPES)
        if (text) addAll(listOf("text/*", "application/json"))
        if (pdf) add(PDF_TYPE)
    }

    fun accepts(files: List<Attachment>) = files.all {
        when (it.mime) {
            TEXT_TYPE -> text
            PDF_TYPE -> pdf
            else -> images && it.mime in IMAGE_TYPES
        }
    }

    companion object {
        fun parse(prompts: JSONObject?, pdf: Boolean): AttachmentSupport {
            val resources = prompts?.opt("embeddedContext") == true
            return AttachmentSupport(prompts?.opt("image") == true, resources, resources && pdf)
        }
    }
}

internal val Attachment.label: String get() = when (mime) {
    TEXT_TYPE -> "Text file: $name"
    PDF_TYPE -> "PDF: $name"
    else -> "Image: $name"
}

@Composable
internal fun AttachmentPicker(
    draft: Draft, support: AttachmentSupport, enabled: Boolean, busy: Boolean,
    loading: (Boolean) -> Unit, update: (Draft) -> Unit, failed: (String?) -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val current by rememberUpdatedState(draft)
    val edit by rememberUpdatedState(update)
    val types = remember(support) { support.types.toTypedArray() }
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri == null) return@rememberLauncherForActivityResult
        loading(true)
        scope.launch {
            try {
                val file = readAttachment(context.contentResolver, uri)
                val snapshot = current
                val issue = withContext(Dispatchers.Default) { attachmentError(snapshot.text, snapshot.files + file) }
                if (issue != null) failed(issue) else edit(current.copy(files = current.files + file))
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (invalid: AttachmentException) {
                failed(invalid.message)
            } catch (_: Exception) {
                failed(UNREADABLE_FILE)
            } finally {
                loading(false)
            }
        }
    }
    if (busy) {
        Box(Modifier.size(48.dp), contentAlignment = Alignment.Center) {
            CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
        }
    } else if (types.isNotEmpty()) {
        IconButton(onClick = {
            failed(null)
            try {
                picker.launch(types)
            } catch (_: ActivityNotFoundException) {
                failed("This phone has no file picker.")
            }
        }, enabled = enabled && draft.files.size < MAX_ATTACHMENTS) {
            Icon(Icons.Rounded.AttachFile, "Attach file")
        }
    }
}

@Composable
internal fun AttachmentStrip(files: List<Attachment>, enabled: Boolean = true, remove: (Attachment) -> Unit) {
    var preview by remember { mutableStateOf<String?>(null) }
    val images = remember(files) { files.filter { it.mime in IMAGE_TYPES } }
    val context = LocalContext.current
    LazyRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
        items(files, key = { it.id }) { file ->
            if (images.size > 1 && file.mime in IMAGE_TYPES) {
                AttachmentThumbnail(file, images.indexOf(file), images.size, enabled, { preview = file.id }, { remove(file) })
                return@items
            }
            Surface(shape = RoundedCornerShape(16.dp), color = MaterialTheme.colorScheme.surfaceContainerHigh) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    TextButton({ preview = file.id }) {
                        val icon = when (file.mime) {
                            TEXT_TYPE -> Icons.Rounded.Description
                            PDF_TYPE -> Icons.Rounded.PictureAsPdf
                            else -> Icons.Rounded.Image
                        }
                        Icon(icon, if (file.mime == PDF_TYPE) "File details" else "Preview", Modifier.size(20.dp))
                        Text(file.name, Modifier.padding(start = 8.dp).widthIn(max = 168.dp), maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                    IconButton({ remove(file) }, enabled = enabled) { Icon(Icons.Rounded.Close, "Remove ${file.name}") }
                }
            }
        }
    }
    val file = files.find { it.id == preview } ?: return
    val close = { preview = null }
    if (file.mime in IMAGE_TYPES) {
        AttachmentGallery(images, file, enabled, remove = { current, adjacent ->
            preview = adjacent?.id
            remove(current)
        }, close = close)
    } else {
        AlertDialog(onDismissRequest = close, title = { Text(file.name, maxLines = 2, overflow = TextOverflow.Ellipsis) }, text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text("${file.mime} · ${Formatter.formatShortFileSize(context, file.size.toLong())}")
                if (file.mime == TEXT_TYPE) {
                    Text(file.data.take(PREVIEW_LIMIT))
                    if (file.data.length > PREVIEW_LIMIT) Text("Preview shortened. The whole file will be sent.")
                }
            }
        }, confirmButton = { TextButton(close) { Text("Close") } })
    }
}
