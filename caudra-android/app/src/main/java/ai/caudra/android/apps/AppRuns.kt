package ai.caudra.android.apps

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import java.net.URLEncoder
import java.text.DateFormat
import java.util.Date
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONObject

private const val RUN_PAGE_SIZE = 25
private const val MAX_RUN_ID = 128
internal const val MAX_RECENT_RUNS = 500

internal enum class RunStatus(val label: String) {
    Started("Started"), Completed("Completed"), Failed("Failed"), Refused("Refused"), Unknown("Unknown")
}

internal class AppRun(val id: String, val tool: String, val status: RunStatus, val principal: String, val at: Long)

internal class RunPage(val runs: List<AppRun> = emptyList(), val next: String? = null) {
    fun merge(before: String?, page: RunPage): RunPage {
        val combined = if (before == null) {
            val fresh = page.runs.mapTo(mutableSetOf()) { it.id }
            if (runs.none { it.id in fresh }) return page
            page.runs + runs
        } else {
            if (before != next) return this
            require(page.next != before)
            runs + page.runs
        }
        val kept = combined.distinctBy { it.id }.take(MAX_RECENT_RUNS)
        val cursor = if (before == null) next else page.next
        return RunPage(kept, cursor.takeIf { kept.size < MAX_RECENT_RUNS })
    }
}

private fun JSONObject.runId(key: String) = (get(key) as String).also { require(it.isNotBlank() && it.length <= MAX_RUN_ID) }

private fun JSONObject.runStatus(): RunStatus {
    val effects = optJSONArray("effects")
    if (optJSONObject("outcome")?.optJSONObject("error")?.opt("kind") == "unknown_outcome" ||
        effects != null && (0 until effects.length()).any { effects.optJSONObject(it)?.opt("outcome") == "unknown" }) return RunStatus.Unknown
    return when (get("status")) {
        "started" -> RunStatus.Started
        "completed" -> RunStatus.Completed
        "failed" -> RunStatus.Failed
        "refused" -> RunStatus.Refused
        else -> RunStatus.Unknown
    }
}

internal fun parseRuns(json: String): RunPage {
    val page = JSONObject(json)
    val rows = page.getJSONArray("runs")
    require(rows.length() <= RUN_PAGE_SIZE)
    val runs = List(rows.length()) { index ->
        val row = rows.getJSONObject(index)
        AppRun(
            row.runId("run"),
            (row.get("tool") as String).takeIf(toolName::matches) ?: "Unknown tool",
            row.runStatus(),
            when (row.get("principal")) {
                "session" -> "Chat session"
                "device" -> "Paired device"
                "command_line" -> "Command line"
                "trigger" -> "Trigger"
                else -> "Unknown caller"
            },
            row.getLong(if (row.isNull("finished_at")) "started_at" else "finished_at"),
        )
    }
    val next = if (page.isNull("next")) null else page.runId("next")
    return RunPage(runs.distinctBy { it.id }, next)
}

internal fun AppSummary.runsPath(before: String?): String {
    val cursor = before?.let { "&before=${URLEncoder.encode(it, "UTF-8")}" }.orEmpty()
    return "$path/runs?limit=$RUN_PAGE_SIZE$cursor"
}

internal enum class RunFailure { Refresh, Older }

internal class RunHistory(private val read: suspend (String?) -> RunPage) {
    private val lock = Mutex()
    var page by mutableStateOf(RunPage())
        private set
    var loading by mutableStateOf(true)
        private set
    var failure by mutableStateOf<RunFailure?>(null)
        private set

    suspend fun load(before: String? = null) = lock.withLock {
        if (before != null && page.next != before) return@withLock
        loading = true
        failure = null
        try {
            val result = read(before)
            currentCoroutineContext().ensureActive()
            page = page.merge(before, result)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            currentCoroutineContext().ensureActive()
            failure = if (before == null) RunFailure.Refresh else RunFailure.Older
        } finally {
            loading = false
        }
    }
}

@Composable
internal fun AppRuns(api: AppsApi, app: AppSummary, refresh: Int) {
    val history = remember(api, app.versionPath) {
        RunHistory { before ->
            withContext(Dispatchers.Default) {
                parseRuns(api.client.request(api.server, "GET", app.runsPath(before)))
            }
        }
    }
    val scope = rememberCoroutineScope()
    val date = remember { DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT) }
    LaunchedEffect(history, refresh) { history.load() }
    val page = history.page
    Column(Modifier.fillMaxSize()) {
        if (history.loading) LinearProgressIndicator(Modifier.fillMaxWidth())
        if (history.failure == RunFailure.Refresh) {
            AppNotice("Couldn’t load recent runs.") { scope.launch { history.load() } }
        } else if (page.runs.isEmpty() && !history.loading) {
            AppNotice("No runs yet.")
        }
        LazyColumn(contentPadding = PaddingValues(horizontal = 20.dp, vertical = 8.dp)) {
            items(page.runs, key = { it.id }) { run ->
                RunRow(run, date.format(Date(run.at)))
                HorizontalDivider()
            }
            if (page.runs.size == MAX_RECENT_RUNS) item {
                Text("Showing the $MAX_RECENT_RUNS most recent runs.", Modifier.padding(vertical = 12.dp))
            }
            page.next?.let { before ->
                item {
                    if (history.failure == RunFailure.Older) {
                        Text("Couldn’t load older runs.", color = MaterialTheme.colorScheme.error)
                    }
                    OutlinedButton(
                        onClick = { scope.launch { history.load(before) } },
                        enabled = !history.loading,
                        modifier = Modifier.fillMaxWidth().padding(vertical = 12.dp),
                    ) { Text("Older runs") }
                }
            }
        }
    }
}

@Composable
private fun RunRow(run: AppRun, whenText: String) {
    val colors = MaterialTheme.colorScheme
    val (background, foreground) = when (run.status) {
        RunStatus.Failed, RunStatus.Refused -> colors.errorContainer to colors.onErrorContainer
        RunStatus.Started -> colors.tertiaryContainer to colors.onTertiaryContainer
        RunStatus.Completed -> colors.primaryContainer to colors.onPrimaryContainer
        RunStatus.Unknown -> colors.surfaceContainerHigh to colors.onSurfaceVariant
    }
    Row(
        Modifier.fillMaxWidth().semantics(mergeDescendants = true) {}.padding(vertical = 12.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(run.tool, style = MaterialTheme.typography.titleSmall)
            Text("${run.principal} · $whenText", style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
        }
        Surface(color = background, contentColor = foreground, shape = MaterialTheme.shapes.medium) {
            Text(run.status.label, Modifier.padding(horizontal = 10.dp, vertical = 6.dp), style = MaterialTheme.typography.labelMedium)
        }
    }
}
