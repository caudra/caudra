package ai.caudra.android.chat

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Image
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import kotlin.io.encoding.Base64
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

private const val THUMBNAIL_LIMIT = 256

@Composable
private fun Thumbnail(file: Attachment, scale: ContentScale) {
    val bitmap = rememberImage(file.id) {
        withContext(Dispatchers.Default) { decodeImage(Base64.decode(file.data), THUMBNAIL_LIMIT) }
    }?.getOrNull()
    if (bitmap == null) Icon(Icons.Rounded.Image, null)
    else Image(bitmap, null, Modifier.fillMaxSize(), contentScale = scale)
}

@Composable
internal fun AttachmentThumbnail(file: Attachment, index: Int, count: Int, enabled: Boolean, open: () -> Unit, remove: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val label = if (count == 1) file.name else "${file.name}, image ${index + 1} of $count"
    Surface(Modifier.size(104.dp, 80.dp), shape = RoundedCornerShape(16.dp), color = colors.surfaceContainerHigh) {
        Box {
            Box(Modifier.fillMaxSize().clickable(role = Role.Button, onClick = open)
                .semantics { contentDescription = "Preview $label" }, contentAlignment = Alignment.Center) {
                Thumbnail(file, ContentScale.Crop)
            }
            IconButton(remove, Modifier.align(Alignment.TopEnd), enabled = enabled) {
                Icon(Icons.Rounded.Close, "Remove $label", Modifier.background(colors.surface, CircleShape).padding(4.dp).size(18.dp))
            }
        }
    }
}

@Composable
internal fun AttachmentGallery(
    images: List<Attachment>, first: Attachment, enabled: Boolean, remove: (Attachment, Attachment?) -> Unit, close: () -> Unit,
) {
    val pager = rememberPagerState(initialPage = images.indexOf(first)) { images.size }
    val page = pager.settledPage.coerceIn(images.indices)
    val file = images[page]
    val zoom = remember(file.id) { ImageZoom() }
    val scope = rememberCoroutineScope()
    val settled = !pager.isScrollInProgress
    ImageDialog(file.name, actions = {
        IconButton({ remove(file, images.getOrNull(page + 1) ?: images.getOrNull(page - 1)) }, enabled = enabled && settled) {
            Icon(Icons.Rounded.DeleteOutline, "Remove image ${file.name}")
        }
    }, close = close) {
        HorizontalPager(pager, Modifier.weight(1f).fillMaxWidth(), userScrollEnabled = images.size > 1 && !zoom.canPan,
            key = { images[it].id }) { index ->
            val image = images[index]
            if (index == page) {
                ImagePage(image.name, { withContext(Dispatchers.Default) { decodeImage(Base64.decode(image.data)) } }, zoom)
            } else {
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { Thumbnail(image, ContentScale.Fit) }
            }
        }
        if (images.size > 1) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.Center, verticalAlignment = Alignment.CenterVertically) {
                IconButton({ scope.launch { pager.animateScrollToPage(page - 1) } }, enabled = settled && page > 0) {
                    Icon(Icons.AutoMirrored.Rounded.KeyboardArrowLeft, "Previous image")
                }
                Text("Image ${page + 1} of ${images.size}", Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                    style = MaterialTheme.typography.labelLarge)
                IconButton({ scope.launch { pager.animateScrollToPage(page + 1) } }, enabled = settled && page < images.lastIndex) {
                    Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, "Next image")
                }
            }
        }
    }
}
