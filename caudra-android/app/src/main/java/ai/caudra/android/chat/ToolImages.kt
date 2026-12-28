package ai.caudra.android.chat

import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import android.util.LruCache
import androidx.compose.foundation.Image
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Fullscreen
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import kotlin.io.encoding.Base64
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import org.json.JSONObject

private const val THUMBNAIL = 768
private const val MAX_ENCODED = (MAX_IMAGE_BYTES + 2) / 3 * 4
internal const val MAX_PDF_BYTES = 16L * 1024 * 1024
private const val MAX_ENCODED_PDF = (MAX_PDF_BYTES + 2) / 3 * 4
private const val MAX_LOADS = 2
private val HASH = Regex("[a-f0-9]{64}")
private val IMAGE_LABEL = Regex("""\[image: (.+) (\S+B) (\d+)x(\d+)(.*)\]""")
private val loads = Semaphore(MAX_LOADS)
internal val LocalToolImages = compositionLocalOf<ToolImages?> { null }

internal sealed interface ToolImage {
    data class Stored(val hash: String, val size: Int) : ToolImage {
        fun path(node: String, session: String): String {
            require(HASH.matches(hash))
            val hint = pathSegment(session)
            val route = if (node == SELF_NODE) "" else "&session=$hint"
            return "${nodePrefix(node)}/media/$hash?in_session=$hint$route"
        }
    }
    class Inline(val data: String) : ToolImage
    data class File(val path: String) : ToolImage
}

internal fun inlineImage(type: String?, data: String?): ToolImage.Inline? =
    if (type in IMAGE_TYPES && data != null && data.length in 1..MAX_ENCODED) ToolImage.Inline(data) else null

internal fun inlinePdf(data: String?): ToolImage.Inline? = data?.takeIf { it.length in 1..MAX_ENCODED_PDF }?.let(ToolImage::Inline)

internal fun storedImage(source: JSONObject): ToolImage.Stored? = stored(source, MAX_IMAGE_BYTES)

internal fun storedPdf(source: JSONObject): ToolImage.Stored? = stored(source, MAX_PDF_BYTES)

private fun stored(source: JSONObject, limit: Long): ToolImage.Stored? {
    val hash = source.text("sha256")?.takeIf(HASH::matches) ?: return null
    val size = source.opt("bytes") as? Int ?: return null
    return if (size in 1..limit) ToolImage.Stored(hash, size) else null
}

internal fun imageResult(kind: String, fields: JSONObject): ToolBody.Media {
    val path = fields.text("path")
    val text = oneLine(fields.text("text")?.takeIf(String::isNotBlank) ?: path ?: "Image")
    val caption = IMAGE_LABEL.matchEntire(text)?.let {
        val (name, size, width, height, note) = it.destructured
        "$name · $width × $height · $size$note"
    } ?: text
    val image = if (kind == "SavedImage") {
        if (fields.has("media")) fields.optJSONObject("media")?.let(::storedImage)
        else path?.let(::rasterPath)?.let(ToolImage::File)
    } else fields.optJSONObject("source")?.let { source ->
        val type = source.text("media_type")
        when (source.text("type")) {
            "media" -> if (type in IMAGE_TYPES) storedImage(source) else null
            "base64" -> inlineImage(type, source.text("data"))
            else -> null
        }
    }
    return ToolBody.Media(caption, image)
}

internal class ToolImages(private val client: ServerClient, private val server: Server, private val node: String, private val session: String) {
    private val cache = object : LruCache<ToolImage.Stored, ByteArray>(MAX_IMAGE_BYTES.toInt()) {
        override fun sizeOf(key: ToolImage.Stored, value: ByteArray) = value.size
    }

    suspend fun bytes(source: ToolImage.Stored): ByteArray =
        cache.get(source) ?: read(source, MAX_IMAGE_BYTES).also { cache.put(source, it) }

    suspend fun pdf(source: ToolImage.Stored): ByteArray = read(source, MAX_PDF_BYTES)

    private suspend fun read(source: ToolImage.Stored, limit: Long) = client.readResource(server, source.path(node, session)) {
        imageBytes(it, source.hash, limit).also { bytes -> require(bytes.size == source.size) }
    }
}

internal suspend fun ToolImage.pdf(images: ToolImages?): ByteArray = when (this) {
    is ToolImage.Inline -> Base64.decode(data)
    is ToolImage.Stored -> requireNotNull(images).pdf(this)
    is ToolImage.File -> error("Project files open in the file viewer")
}

internal suspend fun ToolImage.load(images: ToolImages?, limit: Int = DISPLAY_LIMIT): ImageBitmap = loads.withPermit {
    withContext(Dispatchers.Default) {
        val bytes = when (this@load) {
            is ToolImage.Inline -> Base64.decode(data)
            is ToolImage.Stored -> requireNotNull(images).bytes(this@load)
            is ToolImage.File -> error("Project files open in the file viewer")
        }
        require(bytes.size <= MAX_IMAGE_BYTES)
        decodeImage(bytes, limit)
    }
}

@Composable
internal fun ToolImagePreview(media: ToolBody.Media) {
    val source = media.image ?: return
    val images = LocalToolImages.current
    val file = LocalChatImage.current
    if (source is ToolImage.File) {
        Text(media.caption)
        if (file != null) TextButton({ file(source.path) }) { Text("Open current file") }
        return
    }
    key(images, source) {
        var attempt by remember { mutableIntStateOf(0) }
        var result by remember { mutableStateOf<Result<ImageBitmap>?>(null) }
        var open by remember { mutableStateOf(false) }
        LaunchedEffect(attempt) {
            result = try {
                Result.success(source.load(images, THUMBNAIL))
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                Result.failure(failure)
            }
        }
        val bitmap = result?.getOrNull()
        val colors = MaterialTheme.colorScheme
        DisableSelection {
            val tap = if (bitmap == null) Modifier else Modifier.clickable(role = Role.Button, onClickLabel = "Open image") { open = true }
            Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp)).then(tap), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(12.dp), color = colors.surfaceContainerHigh) {
                    if (bitmap == null) {
                        Box(Modifier.heightIn(min = 112.dp), contentAlignment = Alignment.Center) {
                            if (result == null) CircularProgressIndicator(Modifier.size(24.dp))
                            else Column(horizontalAlignment = Alignment.CenterHorizontally) {
                                Text("Couldn’t load the image.", style = MaterialTheme.typography.bodyMedium)
                                TextButton({ result = null; attempt++ }) { Text("Retry") }
                            }
                        }
                    } else {
                        Box(Modifier.heightIn(min = 72.dp, max = 320.dp), contentAlignment = Alignment.Center) {
                            Image(bitmap, null, Modifier.aspectRatio(bitmap.width.toFloat() / bitmap.height))
                        }
                    }
                }
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(media.caption, Modifier.weight(1f), style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
                    if (bitmap != null) Icon(Icons.Rounded.Fullscreen, null, Modifier.size(20.dp), tint = colors.primary)
                }
            }
        }
        if (open) ChatImage(media.caption, { source.load(images) }) { open = false }
    }
}
