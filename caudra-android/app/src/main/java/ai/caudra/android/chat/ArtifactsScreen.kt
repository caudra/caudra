package ai.caudra.android.chat

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.Image
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.AudioFile
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.Draw
import androidx.compose.material.icons.rounded.Image
import androidx.compose.material.icons.rounded.PictureAsPdf
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.TableChart
import androidx.compose.material.icons.rounded.VideoFile
import androidx.compose.material.icons.rounded.Web
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

internal const val ARTIFACTS = "Artifacts"
private const val SEARCH_THRESHOLD = 12
private const val TILE_IMAGE = 512
private const val TILE_RATIO = 4f / 3
private const val MAX_PREVIEW_BYTES = 512L * 1024
private const val NONE_YET = "No artifacts yet. Pages, images and files from this session show up here."
private const val NONE_MATCH = "No artifacts match these filters."
private const val NO_VIEWER = "The app can’t show this kind of file yet. Open the session in a browser to see it."
private const val NOT_SHOWN = "Couldn’t open this file. It may have been moved, or be too large to show here."
private val TILE_WIDTH = 152.dp
private val DEFAULT_GROUPS = listOf(ArtifactGroup.Made, ArtifactGroup.Attached)

private typealias ReadFile = suspend (path: String, limit: Long) -> ByteArray

private val MediaKind.icon: ImageVector get() = when (this) {
    MediaKind.Image, MediaKind.Svg -> Icons.Rounded.Image
    MediaKind.Page -> Icons.Rounded.Web
    MediaKind.Pdf -> Icons.Rounded.PictureAsPdf
    MediaKind.Csv, MediaKind.Tsv, MediaKind.Sheet -> Icons.Rounded.TableChart
    MediaKind.Markdown -> Icons.Rounded.Description
    MediaKind.Audio -> Icons.Rounded.AudioFile
    MediaKind.Video -> Icons.Rounded.VideoFile
    MediaKind.Drawing -> Icons.Rounded.Draw
}

private val MediaKind.textual get() = this in setOf(MediaKind.Svg, MediaKind.Page, MediaKind.Csv, MediaKind.Tsv, MediaKind.Markdown)

private class OpenArtifacts(val artifacts: List<SessionArtifact>, val first: Int)

@Composable
internal fun ArtifactsScreen(entries: List<Entry>, history: History?, earlier: () -> Unit, read: ReadFile, close: () -> Unit) {
    val artifacts = remember(entries) { sessionArtifacts(entries) }
    var groups by rememberSaveable { mutableStateOf(DEFAULT_GROUPS) }
    var query by rememberSaveable { mutableStateOf("") }
    var opened by remember { mutableStateOf<OpenArtifacts?>(null) }
    val searchable = artifacts.size > SEARCH_THRESHOLD
    val shown = remember(artifacts, groups, query, searchable) { artifacts.filtered(groups.toSet(), if (searchable) query else "") }
    BackHandler(onBack = close)
    Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
        Column(Modifier.safeDrawingPadding()) {
            Row(Modifier.padding(horizontal = 4.dp, vertical = 6.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(close) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
                Text(ARTIFACTS, Modifier.padding(start = 4.dp), style = MaterialTheme.typography.titleLarge)
            }
            Row(Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                for (group in ArtifactGroup.entries) FilterChip(
                    group in groups, { groups = if (group in groups) groups - group else groups + group },
                    { Text("${group.name} ${artifacts.count { it.group == group }}") },
                )
            }
            if (searchable) OutlinedTextField(
                query, { query = it }, Modifier.fillMaxWidth().padding(horizontal = 16.dp),
                placeholder = { Text("Search artifacts") }, leadingIcon = { Icon(Icons.Rounded.Search, null) },
                singleLine = true, shape = RoundedCornerShape(24.dp),
            )
            LazyVerticalGrid(
                GridCells.Adaptive(TILE_WIDTH), Modifier.fillMaxSize(), contentPadding = PaddingValues(16.dp),
                horizontalArrangement = Arrangement.spacedBy(12.dp), verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                if (shown.isEmpty()) item(span = { GridItemSpan(maxLineSpan) }) {
                    Text(if (artifacts.isEmpty()) NONE_YET else NONE_MATCH, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                items(shown, key = { it.id }) { artifact ->
                    ArtifactTile(artifact, read) { opened = OpenArtifacts(shown, shown.indexOf(artifact)) }
                }
                if (history != null) item(span = { GridItemSpan(maxLineSpan) }) {
                    Box(contentAlignment = Alignment.Center) { EarlierMessages(history, earlier) }
                }
            }
        }
    }
    opened?.let { ArtifactPager(it, read) { opened = null } }
}

@Composable
private fun ArtifactTile(artifact: SessionArtifact, read: ReadFile, open: () -> Unit) {
    val latest = artifact.versions.last()
    val colors = MaterialTheme.colorScheme
    Surface(open, shape = RoundedCornerShape(16.dp), color = colors.surfaceContainer) {
        Column {
            Box(Modifier.fillMaxWidth().aspectRatio(TILE_RATIO), contentAlignment = Alignment.Center) { Still(latest, read, ContentScale.Crop) }
            Column(Modifier.padding(12.dp)) {
                Text(artifact.title, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
                val versions = artifact.versions.size
                Text(if (versions == 1) artifact.kind.label else "${artifact.kind.label} · $versions versions",
                    style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
            }
        }
    }
}

private suspend fun MediaView.Picture.load(images: ToolImages?, read: ReadFile, limit: Int = DISPLAY_LIMIT) = when (image) {
    is ToolImage.File -> read(image.path, MAX_IMAGE_BYTES).let { withContext(Dispatchers.Default) { decodeImage(it, limit) } }
    is ToolImage.Stored, is ToolImage.Inline -> image.load(images, limit)
}

private val ShownMedia.key get() = "$id:$hash"

@Composable
private fun Still(media: ShownMedia, read: ReadFile, scale: ContentScale) {
    val images = LocalToolImages.current
    val picture = media.view as? MediaView.Picture
    val bitmap = if (picture == null) null else rememberImage(media.key) { picture.load(images, read, TILE_IMAGE) }?.getOrNull()
    if (bitmap != null) Image(bitmap, null, Modifier.fillMaxSize(), contentScale = scale)
    else Icon(media.kind.icon, null, Modifier.size(40.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
private fun ArtifactPager(opened: OpenArtifacts, read: ReadFile, close: () -> Unit) {
    val artifacts = opened.artifacts
    val pager = rememberPagerState(opened.first) { artifacts.size }
    val scope = rememberCoroutineScope()
    val page = pager.settledPage
    val artifact = artifacts[page]
    var version by remember(page) { mutableIntStateOf(artifact.versions.lastIndex) }
    val zoom = remember(page, version) { ImageZoom() }
    var interacting by remember(page, version) { mutableStateOf(false) }
    val settled = !pager.isScrollInProgress
    ImageDialog(artifact.title, actions = {
        if (interacting) TextButton({ interacting = false }) { Text("Done") }
        if (artifact.versions.size > 1) Versions(artifact.versions.size, version) { version = it }
    }, closeLabel = "Close artifact", close = close) {
        HorizontalPager(pager, Modifier.weight(1f).fillMaxWidth(), userScrollEnabled = !zoom.canPan && !interacting, key = { artifacts[it].id }) { index ->
            if (index == page) key(version) {
                Column(Modifier.fillMaxSize()) { Viewer(artifact.versions[version], read, zoom, interacting) { interacting = true } }
            } else Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { Still(artifacts[index].versions.last(), read, ContentScale.Fit) }
        }
        if (artifacts.size > 1) Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.Center, verticalAlignment = Alignment.CenterVertically) {
            IconButton({ scope.launch { pager.animateScrollToPage(page - 1) } }, enabled = settled && page > 0) {
                Icon(Icons.AutoMirrored.Rounded.KeyboardArrowLeft, "Previous artifact")
            }
            Text("${page + 1} of ${artifacts.size}", Modifier.semantics { liveRegion = LiveRegionMode.Polite }, style = MaterialTheme.typography.labelLarge)
            IconButton({ scope.launch { pager.animateScrollToPage(page + 1) } }, enabled = settled && page < artifacts.lastIndex) {
                Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, "Next artifact")
            }
        }
    }
}

@Composable
private fun Versions(count: Int, version: Int, choose: (Int) -> Unit) {
    var open by remember { mutableStateOf(false) }
    Box {
        TextButton({ open = true }) { Text("Version ${version + 1} of $count") }
        DropdownMenu(open, { open = false }) {
            for (index in count - 1 downTo 0) DropdownMenuItem(
                { Text(if (index == count - 1) "Version ${index + 1} (latest)" else "Version ${index + 1}") },
                { open = false; choose(index) },
            )
        }
    }
}

@Composable
private fun ColumnScope.Viewer(media: ShownMedia, read: ReadFile, zoom: ImageZoom, interacting: Boolean, interact: () -> Unit) {
    val images = LocalToolImages.current
    when (val view = media.view) {
        is MediaView.Frame -> ArtifactPage(view.source, interacting, interact)
        is MediaView.Picture -> ImagePage(media.title, { view.load(images, read) }, zoom)
        is MediaView.Document -> PdfPages(media.title, { view.pdf.pdf(images) }, zoom)
        is MediaView.ProjectFile -> when {
            media.kind == MediaKind.Pdf -> PdfPages(media.title, { read(view.path, MAX_PDF_BYTES) }, zoom)
            media.kind.textual -> FileText { read(view.path, MAX_PREVIEW_BYTES).decodeToString() }
            else -> Notice(NO_VIEWER)
        }
        null -> Notice(NO_VIEWER)
    }
}

@Composable
private fun Notice(text: String) {
    Box(Modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) { Text(text, textAlign = TextAlign.Center) }
}

@Composable
private fun FileText(load: suspend () -> String) {
    var result by remember { mutableStateOf<Result<String>?>(null) }
    LaunchedEffect(Unit) {
        result = try {
            Result.success(load())
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            Result.failure(failure)
        }
    }
    val text = result?.getOrNull()
    when {
        result == null -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
        text == null -> Notice(NOT_SHOWN)
        else -> SelectionContainer(Modifier.verticalScroll(rememberScrollState())) {
            Text(if (text.length > TEXT_PREVIEW_CHARS) cut(text, TEXT_PREVIEW_CHARS) + "\n\nPreview shortened." else text,
                Modifier.fillMaxWidth(), style = MaterialTheme.typography.bodyMedium, fontFamily = FontFamily.Monospace)
        }
    }
}
