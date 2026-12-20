package ai.caudra.android.notifications

import ai.caudra.android.AppTheme
import ai.caudra.android.LocalPhone
import ai.caudra.android.PhonePreferences
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

internal const val ACTIVE_SESSIONS = "Active sessions"
internal const val NO_ACTIVE_SESSIONS = "No sessions are showing live progress."
internal const val SESSION_GONE = "That session’s progress is no longer available."
private const val TITLE_LINES = 2

class ActiveSessionsActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        val phone = PhonePreferences(this).value
        val sessions = TrackerDeck.sessions(applicationContext)
        setContent {
            CompositionLocalProvider(LocalPhone provides phone) {
                AppTheme(window) {
                    val current by sessions.collectAsStateWithLifecycle(null)
                    ActiveSessions(current, ::review, ::unpin, ::finish)
                }
            }
        }
    }

    private suspend fun review(item: TrackedSession): Boolean =
        withContext(Dispatchers.IO) { TrackerDeck.review(this@ActiveSessionsActivity, item) }.also { if (it) finish() }

    private suspend fun unpin(item: TrackedSession) = withContext(Dispatchers.IO) { TrackerDeck.unpin(applicationContext, item) }
}

@Composable
internal fun ActiveSessions(
    sessions: List<TrackedSession>?,
    review: suspend (TrackedSession) -> Boolean,
    unpin: suspend (TrackedSession) -> Unit,
    close: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    var acting by remember { mutableStateOf(false) }
    var gone by remember { mutableStateOf(false) }
    fun act(work: suspend () -> Unit) {
        acting = true
        gone = false
        scope.launch {
            try {
                work()
            } finally {
                acting = false
            }
        }
    }
    Surface(Modifier.fillMaxSize()) {
        Box(Modifier.fillMaxSize().safeDrawingPadding(), contentAlignment = Alignment.TopCenter) {
            Column(Modifier.widthIn(max = 640.dp).fillMaxSize()) {
                Row(Modifier.padding(8.dp), verticalAlignment = Alignment.CenterVertically) {
                    IconButton(close) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Close") }
                    Text(ACTIVE_SESSIONS, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleLarge)
                }
                if (gone) Text(
                    SESSION_GONE,
                    Modifier.padding(horizontal = 24.dp).semantics { liveRegion = LiveRegionMode.Polite },
                    color = MaterialTheme.colorScheme.error,
                )
                when {
                    sessions == null -> Unit
                    sessions.isEmpty() -> Text(
                        NO_ACTIVE_SESSIONS,
                        Modifier.fillMaxWidth().padding(24.dp),
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        textAlign = TextAlign.Center,
                    )
                    else -> {
                        val mixed = sessions.distinctBy { it.instance }.size > 1
                        LazyColumn(contentPadding = PaddingValues(16.dp, 8.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                            items(sessions, key = { "${it.instance}\n${it.snapshot.node}\n${it.snapshot.session}" }) { item ->
                                TrackedRow(item, item.computer.takeIf { mixed }, !acting, { act { gone = !review(item) } }) { act { unpin(item) } }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun TrackedRow(item: TrackedSession, computer: String?, enabled: Boolean, review: () -> Unit, unpin: () -> Unit) {
    val text = item.text
    val colors = MaterialTheme.colorScheme
    Surface(
        Modifier.fillMaxWidth(),
        shape = MaterialTheme.shapes.large,
        color = if (item.waiting) colors.tertiaryContainer else colors.surfaceContainer,
    ) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(text.title, style = MaterialTheme.typography.titleMedium, maxLines = TITLE_LINES, overflow = TextOverflow.Ellipsis)
            computer?.let { Text(it, style = MaterialTheme.typography.labelMedium, maxLines = 1, overflow = TextOverflow.Ellipsis) }
            Text(text.text, style = MaterialTheme.typography.bodyMedium)
            text.subText?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
            item.snapshot.todos?.let { todos ->
                LinearProgressIndicator(
                    progress = { (todos.done + todos.cancelled).toFloat() / todos.total },
                    modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
                )
            }
            FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End)) {
                TextButton(unpin, Modifier.semantics { contentDescription = "Unpin ${text.title}" }, enabled) { Text("Unpin") }
                val reviewLabel = Modifier.semantics { contentDescription = "Review ${text.title}" }
                if (item.waiting) {
                    FilledTonalButton(review, reviewLabel, enabled) { Text("Review") }
                } else {
                    OutlinedButton(review, reviewLabel, enabled) { Text("Review") }
                }
            }
        }
    }
}
