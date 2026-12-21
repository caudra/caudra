package ai.caudra.android.chat

import ai.caudra.android.LocalPhone
import android.animation.ValueAnimator
import android.os.Build
import android.os.SystemClock
import android.provider.Settings
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.tween
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.MotionDurationScale
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.graphics.BlurEffect
import androidx.compose.ui.graphics.ClipOp
import androidx.compose.ui.graphics.TileMode
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.layer.drawLayer
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import kotlin.math.ceil
import kotlin.math.floor
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch

private const val WORD_MS = 200
private const val BLOCK_MS = 150
private const val MAX_LAYER_SIDE = 4096
private const val MAX_LAYER_PIXELS = 2_097_152L
private val BLUR = 2.dp
private val EASE_OUT = CubicBezierEasing(0f, 0f, 0.58f, 1f)

internal class StreamStart {
    private val arrived = SystemClock.uptimeMillis()
    private var seen = false

    fun fresh() = !seen && SystemClock.uptimeMillis() - arrived < WORD_MS
    fun consume() { seen = true }
}

private class Tail(var key: String?, var count: Int, var running: Boolean)

@Composable
internal fun rememberStreamStart(key: String?, count: Int, running: Boolean): StreamStart? {
    val tail = remember { Tail(key, count, running) }
    val start = remember(key, running) {
        if (running && tail.running && count > tail.count && key != tail.key) StreamStart() else null
    }
    SideEffect {
        tail.key = key
        tail.count = count
        tail.running = running
    }
    return start
}

internal enum class Reveal { Off, Still, Append }
internal val LocalReveal = compositionLocalOf { Reveal.Off }

private class Page(var text: String, var pages: Int, var live: Boolean)

@Composable
private fun motionEnabled() = LocalPhone.current.animateReplies && systemMotion()

@Composable
internal fun systemMotion(): Boolean {
    val context = LocalContext.current
    val scale = rememberCoroutineScope().coroutineContext[MotionDurationScale]?.scaleFactor
    if (scale == 0f) return false
    return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) ValueAnimator.areAnimatorsEnabled()
    else remember(context, scale) { Settings.Global.getFloat(context.contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) > 0f }
}

@Composable
internal fun rememberReveal(text: String, pages: Int, streaming: Boolean, start: StreamStart?): Reveal {
    val previous = remember { Page(if (start?.fresh() == true) "" else text, pages, streaming) }
    val enabled = streaming && motionEnabled()
    val reveal = when {
        !enabled -> Reveal.Off
        previous.live && previous.pages == pages && text.length > previous.text.length && text.startsWith(previous.text) -> Reveal.Append
        else -> Reveal.Still
    }
    SideEffect {
        previous.text = text
        previous.pages = pages
        previous.live = enabled
        start?.consume()
    }
    return reveal
}

@Composable
internal fun Modifier.blockReveal(): Modifier {
    val reveal = LocalReveal.current
    if (reveal == Reveal.Off) return this
    var pending by remember { mutableStateOf(if (reveal == Reveal.Append) Animatable(0f) else null) }
    val fade = pending ?: return this
    LaunchedEffect(fade) {
        fade.animateTo(1f, tween(BLOCK_MS, easing = EASE_OUT))
        pending = null
    }
    return graphicsLayer { alpha = fade.value }
}

private data class Arrival(val from: Int, val until: Int, val fade: Animatable<Float, *> = Animatable(0f))

internal class WordReveals(private val scope: CoroutineScope) {
    private var previous = ""
    private var arrivals by mutableStateOf(emptyList<Arrival>())
    private var layout by mutableStateOf<TextLayoutResult?>(null)
    val measure: (TextLayoutResult) -> Unit = { layout = it }

    fun update(text: String, append: Boolean) {
        val before = previous
        previous = text
        if (text == before) return
        if (!append || !text.startsWith(before)) {
            arrivals = emptyList()
            return
        }
        var from = before.length
        if (before.isNotEmpty() && !before.last().isWhitespace()) {
            while (from < text.length && !text[from].isWhitespace()) from++
            val last = arrivals.lastOrNull()
            if (last != null && last.until == before.length && from > before.length) {
                arrivals = arrivals.dropLast(1) + last.copy(until = from)
            }
        }
        while (from < text.length && text[from].isWhitespace()) from++
        if (from == text.length) return
        val arrival = Arrival(from, text.length)
        arrivals = arrivals + arrival
        scope.launch {
            arrival.fade.animateTo(1f, tween(WORD_MS, easing = EASE_OUT))
            arrivals = arrivals.filterNot { it.fade === arrival.fade }
        }
    }

    val draw = Modifier.drawWithCache {
        val result = layout
        val runs = arrivals
        if (result == null || runs.isEmpty() || runs.last().until > result.layoutInput.text.length) {
            return@drawWithCache onDrawWithContent { drawContent() }
        }
        val radius = BLUR.toPx()
        val tail = result.getPathForRange(runs.first().from, runs.last().until)
        val area = tail.getBounds()
        if (area.height > MAX_LAYER_SIDE || area.width > MAX_LAYER_SIDE || area.width * area.height > MAX_LAYER_PIXELS) {
            return@drawWithCache onDrawWithContent { drawContent() }
        }
        val layers = runs.map { run ->
            val path = result.getPathForRange(run.from, run.until)
            val bounds = path.getBounds()
            val x = floor(bounds.left).toInt()
            val y = floor(bounds.top).toInt()
            val width = ceil(bounds.right).toInt() - x
            val height = ceil(bounds.bottom).toInt() - y
            val layer = obtainGraphicsLayer()
            layer.topLeft = IntOffset(x, y)
            layer.record(size = IntSize(width.coerceAtLeast(1), height.coerceAtLeast(1))) {
                translate(-x.toFloat(), -y.toFloat()) { clipPath(path) { this@record.drawContent() } }
            }
            layer
        }
        onDrawWithContent {
            clipPath(tail, ClipOp.Difference) { this@onDrawWithContent.drawContent() }
            val blur = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && drawContext.canvas.nativeCanvas.isHardwareAccelerated
            layers.forEachIndexed { index, layer ->
                val alpha = runs[index].fade.value
                layer.alpha = alpha
                val amount = radius * (1f - alpha)
                layer.renderEffect = if (blur && amount > 0f) BlurEffect(amount, amount, TileMode.Decal) else null
                drawLayer(layer)
            }
        }
    }
}
