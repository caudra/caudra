package ai.caudra.android.review

import android.content.Context
import android.text.format.DateUtils
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Info
import androidx.compose.material.icons.rounded.WarningAmber
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException

private const val SECOND_MS = 1000L
private const val DARK_LUMINANCE = 0.5f
internal val LABEL_WIDTH = 96.dp
private val modifiedLight = Color(0xFFB45309)
private val modifiedDark = Color(0xFFFBBF24)
private val addedLight = Color(0xFF047857)
private val addedDark = Color(0xFF34D399)
private val renamedLight = Color(0xFF0369A1)
private val renamedDark = Color(0xFF38BDF8)

internal sealed interface Load<out T> {
    data object Loading : Load<Nothing>
    data class Done<T>(val value: T) : Load<T>
    data class Failed(val message: String) : Load<Nothing>
}

internal val <T> Load<T>.value: T? get() = (this as? Load.Done)?.value

internal suspend fun <T> load(block: suspend () -> T): Load<T> = try {
    Load.Done(block())
} catch (cancelled: CancellationException) {
    throw cancelled
} catch (error: Exception) {
    Load.Failed(failure(error))
}

@Composable
internal fun <T> rememberLoad(vararg keys: Any?, block: suspend () -> T): Load<T> {
    var state by remember(*keys) { mutableStateOf<Load<T>>(Load.Loading) }
    LaunchedEffect(*keys) { state = load(block) }
    return state
}

internal fun relativeTime(seconds: Long): CharSequence =
    DateUtils.getRelativeTimeSpanString(seconds * SECOND_MS, System.currentTimeMillis(), DateUtils.MINUTE_IN_MILLIS)

internal fun absoluteTime(seconds: Long, context: Context): String = DateUtils.formatDateTime(
    context, seconds * SECOND_MS,
    DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_SHOW_TIME or DateUtils.FORMAT_SHOW_YEAR,
)

internal fun Color.isDark() = luminance() < DARK_LUMINANCE

internal enum class Tone { Info, Warning, Danger }

@Composable
internal fun Notice(text: String, modifier: Modifier = Modifier, tone: Tone = Tone.Info, retry: (() -> Unit)? = null) {
    val colors = MaterialTheme.colorScheme
    val (container, content) = when (tone) {
        Tone.Info -> colors.surfaceContainer to colors.onSurfaceVariant
        Tone.Warning -> colors.tertiaryContainer to colors.onTertiaryContainer
        Tone.Danger -> colors.errorContainer to colors.onErrorContainer
    }
    Surface(modifier.fillMaxWidth(), color = container, contentColor = content, shape = RoundedCornerShape(16.dp)) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Icon(if (tone == Tone.Info) Icons.Rounded.Info else Icons.Rounded.WarningAmber, null, Modifier.size(20.dp))
                Text(text, style = MaterialTheme.typography.bodyMedium)
            }
            if (retry != null) OutlinedButton(onClick = retry) { Text("Try again") }
        }
    }
}

@Composable
internal fun Loading(text: String, modifier: Modifier = Modifier) {
    Row(
        modifier.fillMaxWidth().padding(24.dp), horizontalArrangement = Arrangement.spacedBy(12.dp, Alignment.CenterHorizontally),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
        Text(text, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium)
    }
}

@Composable
internal fun <T> Loaded(state: Load<T>, loading: String, retry: () -> Unit, content: @Composable (T) -> Unit) {
    when (state) {
        Load.Loading -> Loading(loading)
        is Load.Failed -> Notice(state.message, Modifier.padding(16.dp), Tone.Danger, retry)
        is Load.Done -> content(state.value)
    }
}

@Composable
internal fun SectionTitle(text: String, modifier: Modifier = Modifier) {
    Text(
        text, modifier.padding(start = 20.dp, end = 20.dp, top = 24.dp, bottom = 8.dp).semantics { heading() },
        style = MaterialTheme.typography.titleSmall, color = MaterialTheme.colorScheme.primary, fontWeight = FontWeight.SemiBold,
    )
}

@Composable
internal fun Fact(label: String, value: String, mono: Boolean = false) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 4.dp), horizontalArrangement = Arrangement.spacedBy(16.dp)) {
        Text(label, Modifier.width(LABEL_WIDTH), color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium)
        Text(
            value, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium,
            fontFamily = if (mono) FontFamily.Monospace else null,
        )
    }
}

@Composable
internal fun statusColor(status: String): Color {
    val colors = MaterialTheme.colorScheme
    val dark = colors.surface.isDark()
    return when (status) {
        "M" -> if (dark) modifiedDark else modifiedLight
        "A" -> if (dark) addedDark else addedLight
        "R" -> if (dark) renamedDark else renamedLight
        "D", "U" -> colors.error
        else -> colors.onSurfaceVariant
    }
}

@Composable
internal fun FileRow(file: ChangedFile, detail: String?, open: () -> Unit) {
    val word = STATUS_WORDS[file.status] ?: file.status
    val counts = file.stats?.let { "+${it.additions} −${it.deletions}" }
    Surface(onClick = open, modifier = Modifier.fillMaxWidth()) {
        Row(
            Modifier.heightIn(min = 56.dp).padding(horizontal = 20.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Box(Modifier.widthIn(min = 16.dp)) {
                Text(file.status, color = statusColor(file.status), fontFamily = FontFamily.Monospace, fontWeight = FontWeight.Bold)
            }
            Column(Modifier.weight(1f)) {
                val name = file.path.substringAfterLast('/')
                val folder = file.path.substringBeforeLast('/', "")
                Text(name, style = MaterialTheme.typography.bodyLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
                val secondary = listOfNotNull(
                    file.from?.let { "from $it" } ?: folder.takeIf { it.isNotEmpty() }, detail ?: word,
                ).joinToString(" · ")
                Text(
                    secondary, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 2, overflow = TextOverflow.Ellipsis,
                )
            }
            if (counts != null) {
                Text(counts, style = MaterialTheme.typography.labelMedium, fontFamily = FontFamily.Monospace, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    }
}

@Composable
internal fun RefChip(ref: GitRef, lane: Color?) {
    val colors = MaterialTheme.colorScheme
    val head = ref.kind == RefKind.Head
    Surface(
        shape = RoundedCornerShape(6.dp),
        color = when (ref.kind) {
            RefKind.Head -> colors.primary
            RefKind.Tag -> colors.surfaceContainerHigh
            else -> Color.Transparent
        },
        contentColor = if (head) colors.onPrimary else if (ref.kind == RefKind.Remote) colors.onSurfaceVariant else colors.onSurface,
        border = if (head) null else BorderStroke(1.dp, lane ?: colors.outlineVariant),
    ) {
        Text(
            ref.name, Modifier.widthIn(max = 160.dp).padding(horizontal = 6.dp, vertical = 1.dp),
            style = MaterialTheme.typography.labelSmall, maxLines = 1, overflow = TextOverflow.Ellipsis,
        )
    }
}
