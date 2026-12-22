package ai.caudra.android.chat

import ai.caudra.android.LARGE_TEXT
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.spring
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import java.text.NumberFormat
import java.util.Locale
import kotlin.math.ceil
import kotlin.math.roundToLong
import kotlinx.coroutines.delay
import org.json.JSONObject

internal const val PROMPT_PROGRESS = "prompt_progress"
internal const val READING_PROMPT = "Reading prompt"
private const val SMOOTHING = 0.3
private const val MIN_SAMPLE_MS = 120
private const val SHOW_AFTER_MS = 1_000L
private const val SECOND_MS = 1_000.0
private const val MINUTE_SECONDS = 60
private const val KILO = 1_000
private const val PERCENT = 100
private const val MILESTONE = 25
private val BAR_HEIGHT = 4.dp
private val BAR_GAP = 6.dp

internal fun monotonicMs(): Long = System.nanoTime() / 1_000_000

internal data class Prefill(
    val processed: Long, val total: Long, val cached: Long, val startedAt: Long, val perSecond: Double? = null,
    private val countedAt: Long = startedAt, private val counted: Long = processed,
) {
    val percent get() = (processed * PERCENT / total).toInt()
    val milestone get() = percent / MILESTONE * MILESTONE
    val rate get() = perSecond?.let { if (it >= KILO) String.format(Locale.getDefault(), "%.1fk tok/s", it / KILO) else "${it.roundToLong()} tok/s" }
    val facts: List<String>
        get() {
            val number = NumberFormat.getIntegerInstance()
            return listOfNotNull(
                "${number.format(processed)} of ${number.format(total)} tokens",
                cached.takeIf { it > 0 }?.let { "${number.format(it)} from cache" },
                rate,
                perSecond?.let { remaining(ceil((total - processed) / it).toLong()) },
            )
        }

    fun read(processed: Long, cached: Long, now: Long): Prefill {
        val elapsed = now - countedAt
        val advanced = processed - counted
        if (advanced <= 0 || elapsed < MIN_SAMPLE_MS) return copy(processed = processed, cached = cached)
        val sample = advanced * SECOND_MS / elapsed
        return copy(processed = processed, cached = cached, perSecond = perSecond?.let { it + (sample - it) * SMOOTHING } ?: sample,
            countedAt = now, counted = processed)
    }
}

private fun remaining(seconds: Long) =
    if (seconds < MINUTE_SECONDS) "About $seconds s left" else "About ${ceil(seconds / MINUTE_SECONDS.toDouble()).toLong()} min left"

private fun JSONObject.tokens(name: String): Long? = when (val value = opt(name)) {
    is Int -> value.toLong()
    is Long -> value
    else -> null
}?.takeIf { it >= 0 }

internal fun Prefill?.after(event: JSONObject, now: Long): Prefill? {
    val processed = event.tokens("processed") ?: return this
    val total = event.tokens("total") ?: return this
    val cached = (event.tokens("cache") ?: return this).coerceAtMost(processed)
    return when {
        processed >= total -> null
        this == null || total != this.total || processed < this.processed -> Prefill(processed, total, cached, now)
        else -> read(processed, cached, now)
    }
}

@Composable
internal fun lastingPrefill(prefill: Prefill?): Prefill? {
    val started = prefill?.startedAt
    var due by remember(started) { mutableStateOf(started != null && monotonicMs() - started >= SHOW_AFTER_MS) }
    LaunchedEffect(started) {
        if (started != null) {
            delay(started + SHOW_AFTER_MS - monotonicMs())
            due = true
        }
    }
    return prefill.takeIf { due }
}

@Composable
internal fun PrefillRow(prefill: Prefill) {
    val colors = MaterialTheme.colorScheme
    val roomy = LocalDensity.current.fontScale < LARGE_TEXT
    var open by remember { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth().clickable(role = Role.Button, onClickLabel = "Show details") { open = true }.clearAndSetSemantics {
        contentDescription = "$READING_PROMPT, ${prefill.milestone}%"
        liveRegion = LiveRegionMode.Polite
    }, verticalArrangement = Arrangement.spacedBy(BAR_GAP)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
            Text(READING_PROMPT, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium, color = colors.onSurfaceVariant,
                maxLines = 1, overflow = TextOverflow.Ellipsis)
            Text(listOfNotNull("${prefill.percent}%", prefill.rate.takeIf { roomy }).joinToString(" · "),
                style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant, maxLines = 1)
        }
        PrefillBar(prefill, Modifier.fillMaxWidth())
    }
    DropdownMenu(open, { open = false }) {
        Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            prefill.facts.forEach { Text(it, style = MaterialTheme.typography.bodyMedium) }
        }
    }
}

@Composable
internal fun PrefillBar(prefill: Prefill, modifier: Modifier) {
    val colors = MaterialTheme.colorScheme
    val spec = if (systemMotion()) spring<Float>() else snap()
    val read by animateFloatAsState(prefill.processed.toFloat() / prefill.total, spec, label = READING_PROMPT)
    val cached = prefill.cached.toFloat() / prefill.total
    Canvas(modifier.height(BAR_HEIGHT)) {
        val corner = CornerRadius(size.height / 2)
        val track = Path().apply { addRoundRect(RoundRect(0f, 0f, size.width, size.height, corner)) }
        scale(if (layoutDirection == LayoutDirection.Rtl) -1f else 1f, 1f) {
            clipPath(track) {
                section(colors.surfaceVariant, 0f, 1f)
                section(colors.primary, cached, read)
                section(colors.primary.copy(alpha = .45f), 0f, cached)
            }
        }
    }
}

private fun DrawScope.section(color: Color, from: Float, to: Float) {
    if (to > from) drawRect(color, Offset(size.width * from, 0f), Size(size.width * (to - from), size.height))
}
