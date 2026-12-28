package ai.caudra.android.chat

import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.pdf.PdfRenderer
import android.os.ParcelFileDescriptor
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import java.io.File
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

internal const val PDF_STAGING_PREFIX = "caudra-pdf-"
private const val PAGE_SIDE = 2048
internal const val PDF_UNREADABLE = "Couldn’t open this PDF. Close the preview and try again."
internal const val PDF_LOCKED = "This PDF needs a password, so it can’t be previewed here."
private const val PAGE_UNREADABLE = "Couldn’t show this page."

internal fun openPdf(directory: File, bytes: ByteArray): PdfRenderer {
    val file = File.createTempFile(PDF_STAGING_PREFIX, null, directory)
    val descriptor = ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_WRITE)
    try {
        check(file.delete())
        ParcelFileDescriptor.AutoCloseOutputStream(ParcelFileDescriptor.dup(descriptor.fileDescriptor)).use { it.write(bytes) }
        return PdfRenderer(descriptor)
    } catch (failure: Exception) {
        descriptor.close()
        throw failure
    }
}

internal fun PdfRenderer.draw(index: Int): ImageBitmap = openPage(index).use { page ->
    val scale = PAGE_SIDE.toFloat() / maxOf(page.width, page.height, 1)
    fun side(points: Int) = (points * scale).toInt().coerceIn(1, PAGE_SIDE)
    val bitmap = Bitmap.createBitmap(side(page.width), side(page.height), Bitmap.Config.ARGB_8888)
    bitmap.eraseColor(Color.WHITE)
    page.render(bitmap, null, null, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY)
    bitmap.asImageBitmap()
}

@Composable
internal fun PdfPreview(name: String, load: suspend () -> ByteArray, close: () -> Unit) {
    ImageDialog(name, close = close, closeLabel = "Close PDF") { PdfPages(name, load, remember { ImageZoom() }) }
}

@Composable
internal fun ColumnScope.PdfPages(name: String, load: suspend () -> ByteArray, zoom: ImageZoom) {
    val directory = LocalContext.current.cacheDir
    var page by remember { mutableIntStateOf(0) }
    var count by remember { mutableIntStateOf(0) }
    var shown by remember { mutableStateOf<Pair<Int, Result<ImageBitmap>>?>(null) }
    var problem by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(Unit) {
        try {
            withContext(Dispatchers.IO) {
                openPdf(directory, load()).use { pdf ->
                    count = pdf.pageCount
                    snapshotFlow { page }.collect { index ->
                        shown = index to try {
                            Result.success(pdf.draw(index))
                        } catch (failure: Exception) {
                            Result.failure(failure)
                        }
                    }
                }
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: SecurityException) {
            problem = PDF_LOCKED
        } catch (_: Exception) {
            problem = PDF_UNREADABLE
        }
    }
    Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
        val result = shown?.takeIf { it.first == page }?.second
        val bitmap = result?.getOrNull()
        val failure = problem ?: PAGE_UNREADABLE.takeIf { result?.isFailure == true }
        when {
            failure != null -> Text(failure)
            bitmap != null -> key(bitmap) {
                LaunchedEffect(Unit) { zoom.transform(0f) }
                ZoomableImage(bitmap, "Page ${page + 1} of $name", zoom)
            }
            else -> CircularProgressIndicator()
        }
    }
    if (count > 1) Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.Center, verticalAlignment = Alignment.CenterVertically) {
        IconButton({ page-- }, enabled = page > 0) { Icon(Icons.AutoMirrored.Rounded.KeyboardArrowLeft, "Previous page") }
        Text("Page ${page + 1} of $count", Modifier.semantics { liveRegion = LiveRegionMode.Polite }, style = MaterialTheme.typography.labelLarge)
        IconButton({ page++ }, enabled = page < count - 1) { Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, "Next page") }
    }
}
