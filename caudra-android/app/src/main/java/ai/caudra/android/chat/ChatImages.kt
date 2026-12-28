package ai.caudra.android.chat

import ai.caudra.android.files.safePath
import ai.caudra.android.files.sha256
import ai.caudra.android.files.workbenchId
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.Session
import ai.caudra.android.workspace.Catalog
import ai.caudra.android.workspace.parsePlaces
import android.graphics.BitmapFactory
import androidx.compose.foundation.Image
import androidx.compose.foundation.gestures.rememberTransformableState
import androidx.compose.foundation.gestures.transformable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ZoomIn
import androidx.compose.material.icons.rounded.ZoomOut
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.view.WindowCompat
import java.net.URLDecoder
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.Response

internal const val MAX_IMAGE_BYTES = 8L * 1024 * 1024
private const val MAX_IMAGE_PIXELS = 4_194_304L
private const val MAX_DIMENSION = 32_768
internal const val DISPLAY_LIMIT = 4096
private const val MAX_ZOOM = 6f
private val rasterExtensions = setOf("png", "jpg", "jpeg", "webp", "gif")
internal val LocalChatImage = compositionLocalOf<((String) -> Unit)?> { null }

internal fun localImageSource(src: String): String? {
    val path = try {
        URLDecoder.decode(src.substringBefore('?').substringBefore('#').replace("+", "%2B"), "UTF-8")
    } catch (_: IllegalArgumentException) {
        return null
    }
    return rasterPath(path)
}

internal fun rasterPath(path: String): String? {
    if (path.startsWith("//") || ':' in path || '\\' in path || '\uFFFD' in path || !safeText(path)) return null
    return path.takeIf { it.substringAfterLast('.', "").lowercase() in rasterExtensions }
}

internal fun imagePath(path: String, root: String, cwd: String): String? {
    val base = root.replace('\\', '/').trimEnd('/') + "/"
    val directory = cwd.replace('\\', '/').trimEnd('/') + "/"
    if (root.isBlank() || cwd.isBlank() || !directory.startsWith(base)) return null
    val absolute = if (path.startsWith('/')) path else directory + path
    if (!absolute.startsWith(base)) return null
    val relative = ArrayDeque<String>()
    for (part in absolute.removePrefix(base).split('/')) {
        when (part) {
            "", "." -> Unit
            ".." -> if (relative.removeLastOrNull() == null) return null
            else -> if (safePath(part)) relative.addLast(part) else return null
        }
    }
    return relative.joinToString("/").takeIf { it.isNotEmpty() }
}

internal fun imageBytes(response: Response, hash: String?, limit: Long = MAX_IMAGE_BYTES): ByteArray {
    require(response.code == 200)
    val source = requireNotNull(response.body).source()
    require(!source.request(limit + 1))
    val bytes = source.readByteArray()
    require(sha256(bytes) == hash)
    return bytes
}

internal fun imageBounds(bytes: ByteArray): BitmapFactory.Options {
    val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)
    require(options.outMimeType in IMAGE_TYPES && options.outHeight in 1..MAX_DIMENSION && options.outWidth in 1..MAX_DIMENSION)
    return options
}

internal fun decodeImage(bytes: ByteArray, limit: Int = DISPLAY_LIMIT): ImageBitmap {
    val options = imageBounds(bytes)
    options.inJustDecodeBounds = false
    options.inSampleSize = 1
    fun sampled(side: Int) = (side - 1) / options.inSampleSize + 1
    while (sampled(maxOf(options.outWidth, options.outHeight)) > limit ||
        sampled(options.outWidth).toLong() * sampled(options.outHeight) > MAX_IMAGE_PIXELS) {
        options.inSampleSize *= 2
    }
    return requireNotNull(BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)).asImageBitmap()
}

internal suspend fun readProjectFile(client: ServerClient, server: Server, session: Session, path: String, limit: Long): ByteArray {
    val prefix = nodePrefix(session.node)
    val catalog = Catalog(parsePlaces(client.request(server, "GET", "$prefix/projects"), session.node, session.machine))
    val place = requireNotNull(catalog.forSession(session))
    val relative = requireNotNull(imagePath(path, place.root, session.cwd))
    val id = pathSegment(requireNotNull(place.workbenchId()))
    return client.readResource(server, "$prefix/worktrees/$id/read?path=${pathSegment(relative)}") {
        imageBytes(it, it.header("x-caudra-content-hash"), limit)
    }
}

internal suspend fun loadImage(client: ServerClient, server: Server, session: Session, path: String): ImageBitmap {
    val bytes = readProjectFile(client, server, session, path, MAX_IMAGE_BYTES)
    return withContext(Dispatchers.Default) { decodeImage(bytes) }
}

@Composable
internal fun ChatImage(path: String, load: suspend () -> ImageBitmap, actions: @Composable () -> Unit = {}, close: () -> Unit) {
    ImageDialog(path, actions, close = close) { ImagePage(path, load) }
}

@Composable
internal fun rememberImage(id: String, load: suspend () -> ImageBitmap): Result<ImageBitmap>? {
    var result by remember(id) { mutableStateOf<Result<ImageBitmap>?>(null) }
    LaunchedEffect(id) {
        result = try {
            Result.success(load())
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            Result.failure(failure)
        }
    }
    return result
}

@Composable
internal fun ImageDialog(
    title: String, actions: @Composable () -> Unit = {}, closeLabel: String = "Close image", close: () -> Unit,
    content: @Composable ColumnScope.() -> Unit,
) {
    FullScreenDialog(close) {
        Column(Modifier.safeDrawingPadding().padding(12.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(title, Modifier.weight(1f), style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
                actions()
                IconButton(close) { Icon(Icons.Rounded.Close, closeLabel) }
            }
            content()
        }
    }
}

internal class ImageZoom {
    var scale by mutableFloatStateOf(1f)
        private set
    var offset by mutableStateOf(Offset.Zero)
        private set
    private var viewport = IntSize.Zero
    private var fitted = Size.Zero
    val canPan get() = scale > 1f

    fun resize(size: IntSize, width: Int, height: Int) {
        viewport = size
        val fit = minOf(size.width.toFloat() / width, size.height.toFloat() / height)
        fitted = Size(width * fit, height * fit)
        transform(1f)
    }

    fun transform(zoom: Float, pan: Offset = Offset.Zero) {
        scale = (scale * zoom).coerceIn(1f, MAX_ZOOM)
        if (!canPan) {
            offset = Offset.Zero
            return
        }
        val x = (fitted.width * scale - viewport.width).coerceAtLeast(0f) / 2
        val y = (fitted.height * scale - viewport.height).coerceAtLeast(0f) / 2
        offset = Offset((offset.x + pan.x).coerceIn(-x, x), (offset.y + pan.y).coerceIn(-y, y))
    }
}

@Composable
internal fun ImagePage(path: String, load: suspend () -> ImageBitmap, zoom: ImageZoom = remember(path) { ImageZoom() }) {
    val result = rememberImage(path, load)
    val bitmap = result?.getOrNull()
    if (bitmap == null) {
        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            if (result == null) CircularProgressIndicator()
            else Text("Couldn’t open this image. Check the file location, size and format.")
        }
        return
    }
    ZoomableImage(bitmap, path.substringAfterLast('/'), zoom)
}

@Composable
internal fun ZoomableImage(bitmap: ImageBitmap, description: String, zoom: ImageZoom) {
    Column(Modifier.fillMaxSize()) {
        val gestures = rememberTransformableState { factor, pan, _ -> zoom.transform(factor, pan) }
        Box(Modifier.weight(1f).fillMaxWidth().clipToBounds().onSizeChanged { zoom.resize(it, bitmap.width, bitmap.height) }
            .transformable(gestures, canPan = { zoom.canPan })) {
            Image(bitmap, description, Modifier.fillMaxSize().graphicsLayer {
                scaleX = zoom.scale
                scaleY = zoom.scale
                translationX = zoom.offset.x
                translationY = zoom.offset.y
            })
        }
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.Center) {
            IconButton({ zoom.transform(0.5f) }, enabled = zoom.canPan) { Icon(Icons.Rounded.ZoomOut, "Zoom out") }
            TextButton({ zoom.transform(0f) }) { Text("Fit image") }
            IconButton({ zoom.transform(2f) }, enabled = zoom.scale < MAX_ZOOM) { Icon(Icons.Rounded.ZoomIn, "Zoom in") }
        }
    }
}

@Composable
internal fun FullScreenDialog(close: () -> Unit, content: @Composable () -> Unit) {
    Dialog(onDismissRequest = close, properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false)) {
        val view = LocalView.current
        val light = MaterialTheme.colorScheme.surface.luminance() > 0.5f
        SideEffect {
            (view.parent as? DialogWindowProvider)?.window?.let { window ->
                WindowCompat.getInsetsController(window, view).apply {
                    isAppearanceLightStatusBars = light
                    isAppearanceLightNavigationBars = light
                }
            }
        }
        Surface(Modifier.fillMaxSize(), content = content)
    }
}
