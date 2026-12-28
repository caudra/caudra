package ai.caudra.android.chat

import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Fullscreen
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.delay
import kotlinx.coroutines.withTimeoutOrNull

private const val MAX_FRAMES = 2
private const val INITIAL_HEIGHT = 360
private const val LOAD_TIMEOUT = 15000L
private const val SETTLE_MS = 140L
internal val LocalArtifacts = compositionLocalOf<Artifacts?> { null }

internal class Artifacts(val load: suspend (ArtifactSource) -> ByteArray) {
    constructor(client: ServerClient, server: Server, node: String, session: String) : this({ it.load(client, server, node, session) })

    private val active = mutableStateListOf<Any>()

    fun open(slot: Any, requested: Boolean) {
        if (slot in active) return
        if (active.size == MAX_FRAMES) {
            if (!requested) return
            active.removeAt(0)
        }
        active.add(slot)
    }

    fun close(slot: Any) { active.remove(slot) }
    operator fun contains(slot: Any) = slot in active
}

@Composable
internal fun ArtifactPreview(source: ArtifactSource) {
    val artifacts = LocalArtifacts.current
    if (artifacts == null) {
        Text(source.title)
        return
    }
    key(artifacts, source) {
        val slot = remember { Any() }
        DisposableEffect(slot) {
            artifacts.open(slot, requested = false)
            onDispose { artifacts.close(slot) }
        }
        if (slot in artifacts) {
            var attempt by remember { mutableIntStateOf(0) }
            key(attempt) { LiveArtifact(source, artifacts) { attempt++ } }
        } else {
            TextButton({ artifacts.open(slot, requested = true) }) { Text("Show ${source.title}") }
        }
    }
}

private class LiveFrame {
    var view by mutableStateOf<ArtifactFrame?>(null)
    var failed by mutableStateOf(false)
    var ready by mutableStateOf(false)
}

@Composable
private fun rememberLiveFrame(source: ArtifactSource, artifacts: Artifacts, accessible: Boolean, resize: (Int) -> Unit): LiveFrame {
    val context = LocalContext.current
    val dark = MaterialTheme.colorScheme.surface.luminance() < 0.5f
    val live = remember { LiveFrame() }
    LaunchedEffect(context) {
        delay(SETTLE_MS)
        try {
            val loaded = CompletableDeferred<Unit>()
            val opened = withTimeoutOrNull(LOAD_TIMEOUT) {
                val bytes = artifacts.load(source)
                live.view = ArtifactFrame(context, bytes, source.svg, dark, resize, { live.failed = true }).also { view ->
                    view.ready { loaded.complete(Unit) }
                }
                loaded.await()
            }
            if (opened == null) live.failed = true else {
                live.ready = true
                awaitCancellation()
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            live.failed = true
        } finally {
            live.view?.close()
        }
    }
    SideEffect {
        live.view?.theme(dark)
        live.view?.importantForAccessibility = if (accessible) View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
            else View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
    }
    return live
}

/** [source] filling its place, which takes touches only once [interacting], so a pager around it can still be swiped. */
@Composable
internal fun ArtifactPage(source: ArtifactSource, interacting: Boolean, interact: () -> Unit) {
    val artifacts = LocalArtifacts.current ?: return
    val slot = remember { Any() }
    DisposableEffect(slot) {
        artifacts.open(slot, requested = true)
        onDispose { artifacts.close(slot) }
    }
    if (slot !in artifacts) return
    var attempt by remember { mutableIntStateOf(0) }
    key(attempt) {
        val live = rememberLiveFrame(source, artifacts, accessible = true) {}
        val view = live.view
        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            if (live.failed) Column(horizontalAlignment = Alignment.CenterHorizontally) {
                Text("Couldn’t open this preview.")
                TextButton({ attempt++ }) { Text("Retry") }
            } else {
                if (view != null) FrameHost(view)
                if (!live.ready) CircularProgressIndicator()
                else if (!interacting) TapToInteract(interact)
            }
        }
    }
}

@Composable
private fun BoxScope.TapToInteract(interact: () -> Unit) {
    Box(Modifier.matchParentSize().clickable(role = Role.Button, onClick = interact), contentAlignment = Alignment.BottomEnd) {
        Surface(Modifier.padding(8.dp), shape = RoundedCornerShape(20.dp), shadowElevation = 2.dp) {
            Text("Tap to interact", Modifier.padding(horizontal = 12.dp, vertical = 8.dp), style = MaterialTheme.typography.labelLarge)
        }
    }
}

@Composable
private fun LiveArtifact(source: ArtifactSource, artifacts: Artifacts, retry: () -> Unit) {
    var height by remember { mutableIntStateOf(INITIAL_HEIGHT) }
    var interacting by remember { mutableStateOf(false) }
    var expanded by remember { mutableStateOf(false) }
    val live = rememberLiveFrame(source, artifacts, interacting || expanded || source.svg) { if (!expanded) height = it }
    val view = live.view
    val failed = live.failed
    val ready = live.ready
    Row(Modifier.fillMaxWidth().heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
        Title(source.title, Modifier.weight(1f))
        if (interacting && !failed) TextButton({ interacting = false }) { Text("Scroll chat") }
        if (ready && !failed) IconButton({ expanded = true }) { Icon(Icons.Rounded.Fullscreen, "Full screen") }
    }
    if (failed) {
        Text("Couldn’t open this preview.")
        TextButton(retry) { Text("Retry") }
        return
    }
    val size = if (source.aspectRatio != null && !ready) {
        Modifier.heightIn(ARTIFACT_FRAME_SVG_MIN_HEIGHT.dp, ARTIFACT_FRAME_MAX_HEIGHT.dp).aspectRatio(source.aspectRatio)
    } else Modifier.height(height.dp)
    Box(Modifier.fillMaxWidth().then(size).clip(RoundedCornerShape(12.dp)), contentAlignment = Alignment.Center) {
        if (view != null && !expanded) FrameHost(view)
        when {
            !ready -> Text("Loading preview…")
            source.svg -> Box(Modifier.matchParentSize().clickable(role = Role.Button, onClickLabel = "Open SVG") { expanded = true })
            !interacting -> TapToInteract { interacting = true }
        }
    }
    if (expanded && view != null) FullScreenDialog({ expanded = false }) {
        Column(Modifier.safeDrawingPadding()) {
            Row(Modifier.padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                Title(source.title, Modifier.weight(1f))
                IconButton({ expanded = false }) { Icon(Icons.Rounded.Close, "Close preview") }
            }
            FrameHost(view)
        }
    }
}

@Composable
private fun Title(text: String, modifier: Modifier) {
    Text(text, modifier, style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
}

@Composable
private fun FrameHost(frame: ArtifactFrame) {
    AndroidView(
        factory = { context ->
            (frame.parent as? ViewGroup)?.removeView(frame)
            FrameLayout(context).apply { addView(frame) }
        },
        modifier = Modifier.fillMaxSize(),
        onRelease = { it.removeAllViews() },
    )
}
