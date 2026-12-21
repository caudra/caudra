package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import android.graphics.Bitmap
import android.graphics.Color
import android.webkit.WebView
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.click
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.test.filters.SdkSuppress
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.abs
import kotlin.math.ceil

private const val TAG = "artifact"
private const val FRAME_HEIGHT = 240
private const val TIMEOUT_MS = 15_000L
private const val CHECKS = 14
private const val PASSED = 300 + CHECKS
private const val IGNORED = 640
private const val TAPPED = 950
private const val LIGHT = 1050
private const val DARK = 1100
private const val SVG_RATIO = 4
private const val THEMED_WEBVIEW = 129

private val PAGE = """<!doctype html><meta name="viewport" content="width=device-width">
<style>html,body{margin:0;height:100%}button{width:100%;height:100%;background:#0000ff}</style>
<button id="tap" aria-label="Tap"></button>
<script>
const post = height => parent.postMessage({ type: 'caudra:height', version: 1, height }, '*');
parent.postMessage({ type: 'caudra:height', version: 1, height: $IGNORED, extra: true }, '*');
parent.postMessage({ type: 'caudra:height', version: 2, height: $IGNORED }, '*');
parent.postMessage({ type: 'caudra:height', version: 1, height: '$IGNORED' }, '*');
parent.postMessage({ type: 'caudra:size', version: 1, height: $IGNORED }, '*');
let clicks = 0;
const throws = run => { try { run(); return false } catch { return true } };
const settles = start => new Promise(resolve => start(() => resolve(false), () => resolve(true))).catch(() => true);
const theme = new Promise(resolve => addEventListener('message', event => {
  const data = event.data;
  if (event.source !== parent || data?.type !== 'caudra:theme' || data.version !== 1) return;
  if (clicks > 0) post(data.theme === 'dark' ? $DARK : $LIGHT);
  resolve(data.theme === 'dark' && Object.keys(data.colors).length === 9);
}));
try { top.location.href = 'https://example.com/'; } catch {}
const popup = window.open('https://example.com/') === null;
Promise.all([
  theme,
  popup,
  window.origin === 'null',
  throws(() => localStorage.length),
  throws(() => document.cookie),
  throws(() => parent.document.body),
  typeof window.Android === 'undefined' && !location.search && !document.referrer,
  fetch('file:///android_asset/diagram.js').then(() => false, () => true),
  fetch('content://media/external/images/media').then(() => false, () => true),
  fetch('https://example.com/').then(() => false, () => true),
  settles((open, blocked) => { const image = new Image(); image.onload = open; image.onerror = blocked; image.src = 'https://example.com/pixel.png'; }),
  settles((open, blocked) => { const script = document.createElement('script'); script.onload = open; script.onerror = blocked; script.src = 'https://example.com/remote.js'; document.head.appendChild(script); }),
  settles((open, blocked) => { const socket = new WebSocket('wss://example.com/'); socket.onopen = open; socket.onerror = blocked; }),
  settles((open, blocked) => { const request = indexedDB.open('artifact'); request.onsuccess = open; request.onerror = blocked; }),
]).then(results => post(300 + results.filter(Boolean).length));
document.getElementById('tap').onclick = () => {
  clicks += 1;
  post([$TAPPED, 99999, 10][clicks - 1] ?? $TAPPED);
};
</script>"""

private const val SVG = """<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 100">
<style>rect{fill:#00ff00}@media (prefers-color-scheme: dark){rect{fill:#0000ff}}</style>
<rect width="400" height="100"/>
<script>document.querySelector('rect').style.fill = '#ff0000';</script>
</svg>"""

class ArtifactFrameTest {
    @get:Rule val ui = createComposeRule()
    private val heights = CopyOnWriteArrayList<Int>()
    private val failed = AtomicBoolean()

    @Test fun changingSessionsDiscardsTheFrameButMaximizingAndClosingKeepIt() {
        val source = ArtifactSource("a".repeat(64), PAGE.length, "Build activity", false, null)
        val attempts = mutableListOf<String>()
        fun session(name: String) = Artifacts {
            attempts.add(name)
            if (attempts.size == 1) error("Unavailable")
            PAGE.toByteArray()
        }
        val current = mutableStateOf(session("first"))
        ui.setContent {
            CaudraTheme {
                CompositionLocalProvider(LocalArtifacts provides current.value) { Column { ArtifactPreview(source) } }
            }
        }
        fun await(label: String) = ui.waitUntil(TIMEOUT_MS) { ui.onAllNodesWithText(label).fetchSemanticsNodes().isNotEmpty() }
        await("Retry")
        ui.onNodeWithText("Retry").performClick()
        await("Tap to interact")
        ui.onNodeWithText("Tap to interact").performClick()
        ui.onNodeWithContentDescription("Full screen").performClick()
        ui.onNodeWithContentDescription("Close preview").performClick()
        ui.onNodeWithText("Scroll chat").assertExists()
        ui.runOnIdle { current.value = session("second") }
        await("Tap to interact")
        ui.runOnIdle { assertEquals(listOf("first", "first", "second"), attempts) }
    }

    @Test fun aLongBatchOnlyOpensTwoFramesUntilTheReaderChoosesAnother() {
        val windows = Artifacts { error("Not requested") }
        val cards = List(100) { Any() }
        cards.forEach { windows.open(it, requested = false) }
        assertEquals(cards.take(2), cards.filter { it in windows })
        windows.open(cards.last(), requested = true)
        assertEquals(listOf(cards[1], cards.last()), cards.filter { it in windows })
        windows.close(cards[1])
        assertEquals(listOf(cards.last()), cards.filter { it in windows })
    }

    private fun show(bytes: ByteArray, svg: Boolean, dark: Boolean): ArtifactFrame {
        var shown: ArtifactFrame? = null
        ui.setContent {
            AndroidView(
                factory = { context ->
                    ArtifactFrame(context, bytes, svg, dark, { heights.add(it) }, { failed.set(true) }).also { shown = it }
                },
                modifier = Modifier.fillMaxWidth().height(FRAME_HEIGHT.dp).testTag(TAG),
                onRelease = { it.close() },
            )
        }
        return ui.runOnIdle { checkNotNull(shown) }
    }

    private fun awaitHeight(expected: Int) {
        ui.waitUntil(TIMEOUT_MS) { heights.lastOrNull() == expected || failed.get() }
        assertFalse(failed.get())
        assertEquals(expected, heights.last())
    }

    private fun tap() = ui.onNodeWithTag(TAG).performTouchInput { click() }

    private fun center(): Int {
        val image: Bitmap = ui.onNodeWithTag(TAG).captureToImage().asAndroidBitmap()
        return image.getPixel(image.width / 2, image.height / 2)
    }

    private fun awaitColor(matches: (Int) -> Boolean) {
        ui.waitUntil(TIMEOUT_MS) { matches(center()) }
        assertFalse(failed.get())
    }

    @SdkSuppress(minSdkVersion = 26)
    @Test fun htmlRunsInteractivelyInAnOfflineSandboxAndOnlyAcceptsValidHeights() {
        val frame = show(PAGE.toByteArray(), svg = false, dark = true)
        var ready = false
        ui.runOnIdle { frame.ready { ready = true } }
        awaitHeight(PASSED)
        awaitColor { Color.blue(it) > 200 && Color.red(it) < 60 }
        ui.runOnIdle { assertTrue(ready) }
        tap()
        awaitHeight(TAPPED)
        ui.runOnIdle { frame.theme(false) }
        awaitHeight(LIGHT)
        ui.runOnIdle { frame.theme(true) }
        awaitHeight(DARK)
        tap()
        awaitHeight(ARTIFACT_FRAME_MAX_HEIGHT)
        tap()
        awaitHeight(ARTIFACT_FRAME_MIN_HEIGHT)
        assertFalse(IGNORED in heights)
        assertTrue(heights.all { it in ARTIFACT_FRAME_MIN_HEIGHT..ARTIFACT_FRAME_MAX_HEIGHT })
        ui.runOnIdle {
            frame.close()
            frame.theme(false)
            frame.close()
        }
        assertFalse(failed.get())
    }

    @SdkSuppress(minSdkVersion = 26)
    @Test fun svgNeverRunsScriptsAndSizesToItsAspectRatio() {
        val frame = show(SVG.toByteArray(), svg = true, dark = false)
        ui.waitUntil(TIMEOUT_MS) { heights.isNotEmpty() || failed.get() }
        assertFalse(failed.get())
        val width = ui.runOnIdle { frame.width / frame.resources.displayMetrics.density }
        val expected = ceil(width / SVG_RATIO).toInt().coerceIn(ARTIFACT_FRAME_SVG_MIN_HEIGHT, ARTIFACT_FRAME_MAX_HEIGHT)
        assertTrue("height ${heights.last()} for width $width", abs(heights.last() - expected) <= 1)
        awaitColor { Color.red(it) < 60 && (Color.green(it) > 200 || Color.blue(it) > 200) }
    }

    @SdkSuppress(minSdkVersion = 26)
    @Test fun svgFollowsTheAppTheme() {
        val major = WebView.getCurrentWebViewPackage()?.versionName?.substringBefore('.')?.toIntOrNull() ?: 0
        assumeTrue(major >= THEMED_WEBVIEW)
        val frame = show(SVG.toByteArray(), svg = true, dark = false)
        awaitColor { Color.green(it) > 200 && Color.blue(it) < 60 }
        ui.runOnIdle { frame.theme(true) }
        awaitColor { Color.blue(it) > 200 && Color.green(it) < 60 }
        ui.runOnIdle { frame.theme(false) }
        awaitColor { Color.green(it) > 200 && Color.blue(it) < 60 }
        assertTrue(Color.red(center()) < 60)
    }

    @Test fun oversizedArtifactFailsWithoutLoading() {
        show(ByteArray(MAX_ARTIFACT_BYTES + 1), svg = false, dark = false)
        ui.waitUntil(TIMEOUT_MS) { failed.get() }
        assertTrue(heights.isEmpty())
    }
}
