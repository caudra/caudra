package ai.caudra.android.apps

import android.util.JsonReader
import android.util.JsonToken
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.SecureFlagPolicy
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.json.JSONArray
import org.json.JSONObject
import java.io.StringReader

private const val INVALID_INPUT = "Enter valid JSON. Use {} if the tool needs no input."
private const val TOO_LARGE = "The input exceeds 256 KB."
private const val BLOCK_LENGTH = 1024
private val invisible = Regex("[\u061c\u200b-\u200f\u2028-\u202e\u2066-\u2069\ufeff]")

internal fun visibleText(text: String) = invisible.replace(text) { "\\u${it.value.single().code.toString(16).padStart(4, '0')}" }

private fun jsonBlocks(value: Any): List<String> = buildList {
    val text = visibleText(jsonText(value))
    var start = 0
    while (start < text.length) {
        var end = (start + BLOCK_LENGTH).coerceAtMost(text.length)
        if (end < text.length && text[end].isLowSurrogate()) end++
        add(text.substring(start, end))
        start = end
    }
}

private fun JsonReader.value(depth: Int): Any {
    require(depth <= 64)
    return when (peek()) {
        JsonToken.BEGIN_ARRAY -> JSONArray().apply {
            beginArray()
            while (hasNext()) put(value(depth + 1))
            endArray()
        }
        JsonToken.BEGIN_OBJECT -> JSONObject().apply {
            beginObject()
            while (hasNext()) {
                val name = nextName()
                require(!has(name))
                put(name, value(depth + 1))
            }
            endObject()
        }
        JsonToken.STRING -> nextString()
        JsonToken.BOOLEAN -> nextBoolean()
        JsonToken.NULL -> { nextNull(); JSONObject.NULL }
        JsonToken.NUMBER -> nextString().let { number ->
            number.toLongOrNull() ?: number.toDouble().also { require(it.isFinite()) }
        }
        else -> throw IllegalArgumentException()
    }
}

internal fun readInput(text: String) = JsonReader(StringReader("[$text]")).use { reader ->
    reader.beginArray()
    val input = reader.value(0)
    reader.endArray()
    require(reader.peek() == JsonToken.END_DOCUMENT)
    input
}

internal class Reviews {
    class Prompt(val call: ToolCall, val confirmation: Confirmation?) {
        val answer = CompletableDeferred<Boolean>()
    }

    private val lock = Mutex()
    var current by mutableStateOf<Prompt?>(null)
        private set

    suspend fun ask(call: ToolCall, confirmation: Confirmation? = null): Boolean = lock.withLock {
        val prompt = Prompt(call, confirmation)
        current = prompt
        try {
            prompt.answer.await()
        } finally {
            current = null
        }
    }
}

@Composable
internal fun ReviewDialog(api: AppsApi, app: AppSummary, reviews: Reviews) {
    val prompt = reviews.current ?: return
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val tool = prompt.call.tool
    val request = prompt.confirmation
    val destructive = tool.destructive || request?.destructive == true
    val description = request?.description ?: tool.description
    val warning = when {
        destructive -> "This tool may delete or overwrite data."
        request != null || !tool.readOnly -> "This tool can change data."
        else -> "This tool is read-only."
    }
    key(prompt) {
        Dialog(
            onDismissRequest = { prompt.answer.complete(false) },
            properties = DialogProperties(usePlatformDefaultWidth = false, securePolicy = SecureFlagPolicy.SecureOn),
        ) {
            Surface(Modifier.fillMaxSize()) {
                Column(Modifier.padding(20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    val state = rememberLazyListState()
                    val atEnd by remember {
                        derivedStateOf { state.layoutInfo.totalItemsCount > 0 && !state.canScrollForward }
                    }
                    val input = remember { jsonBlocks(prompt.call.input) }
                    LazyColumn(
                        modifier = Modifier.weight(1f).fillMaxWidth(),
                        state = state,
                    ) {
                        item {
                            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                                Text(if (request == null) "Review call" else "Allow this call?", style = MaterialTheme.typography.headlineSmall)
                                Text("${app.name} · ${tool.name}", style = MaterialTheme.typography.titleLarge)
                                Text(visibleText(api.server.name), color = MaterialTheme.colorScheme.onSurfaceVariant)
                                if (description.isNotBlank()) Text(visibleText(description))
                                Text(warning, color = if (destructive) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.primary)
                            }
                        }
                        items(request?.connections.orEmpty()) { evidence ->
                            Surface(
                                Modifier.fillMaxWidth().padding(top = 12.dp),
                                shape = MaterialTheme.shapes.large,
                                color = MaterialTheme.colorScheme.surfaceContainer,
                            ) { Text(visibleText(evidence), Modifier.padding(16.dp)) }
                        }
                        item { Text("Input", Modifier.padding(vertical = 12.dp), style = MaterialTheme.typography.titleMedium) }
                        items(input) { part -> JsonBlock(part) }
                    }
                    if (!atEnd) Text("Scroll to the end to review the full call.", style = MaterialTheme.typography.bodyMedium)
                    Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        OutlinedButton(onClick = { prompt.answer.complete(false) }, modifier = Modifier.weight(1f)) {
                            Text(if (request == null) "Edit input" else "Decline")
                        }
                        Button(
                            onClick = { if (atEnd) prompt.answer.complete(lifecycle.currentState == Lifecycle.State.RESUMED) },
                            enabled = atEnd,
                            modifier = Modifier.weight(1f),
                            colors = if (destructive) ButtonDefaults.buttonColors(
                                containerColor = MaterialTheme.colorScheme.error,
                                contentColor = MaterialTheme.colorScheme.onError,
                            ) else ButtonDefaults.buttonColors(),
                        ) { Text(if (request == null) "Run tool" else "Allow once") }
                    }
                }
            }
        }
    }
}

@Composable
private fun JsonBlock(text: String) {
    SelectionContainer {
        Text(text, style = MaterialTheme.typography.bodyMedium, fontFamily = FontFamily.Monospace)
    }
}

@Composable
internal fun ToolRunner(api: AppsApi, app: AppSummary, tool: AppTool) {
    val reviews = remember { Reviews() }
    val scope = rememberCoroutineScope()
    var draft by remember { mutableStateOf("{}") }
    var error by remember { mutableStateOf<String?>(null) }
    var outcome by remember { mutableStateOf<Outcome?>(null) }
    var busy by remember { mutableStateOf(false) }
    var stale by remember { mutableStateOf(false) }

    fun review() {
        if (busy || stale) return
        if (draft.toByteArray().size > MAX_INPUT_BYTES) {
            error = TOO_LARGE
            return
        }
        val input = try {
            readInput(draft)
        } catch (_: Exception) {
            error = INVALID_INPUT
            return
        }
        if (jsonText(input).toByteArray().size > MAX_INPUT_BYTES) {
            error = TOO_LARGE
            return
        }
        val call = ToolCall(tool, input)
        busy = true
        error = null
        outcome = null
        scope.launch {
            try {
                if (reviews.ask(call)) outcome = api.run(app, call) { reviews.ask(call, it) }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: RevisionChanged) {
                stale = true
                error = APP_CHANGED
            } catch (_: Exception) {
                error = NO_RESULT
            } finally {
                busy = false
            }
        }
    }

    val output = remember(outcome) { (outcome as? Outcome.Success)?.let { jsonBlocks(it.value) } }
    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(20.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        item { Text(tool.name, style = MaterialTheme.typography.headlineSmall) }
        if (tool.description.isNotBlank()) item { Text(tool.description) }
        item {
            OutlinedTextField(
                value = draft,
                onValueChange = { draft = it; error = null; outcome = null },
                enabled = !busy && !stale,
                label = { Text("Input (JSON)") },
                textStyle = MaterialTheme.typography.bodyLarge.copy(fontFamily = FontFamily.Monospace),
                modifier = Modifier.fillMaxWidth(),
                minLines = 4,
                maxLines = 10,
            )
        }
        error?.let { message -> item { Text(message, color = MaterialTheme.colorScheme.error) } }
        item { Button(onClick = ::review, enabled = !busy && !stale, modifier = Modifier.fillMaxWidth()) { Text("Review call") } }
        if (busy && reviews.current == null) {
            item { LinearProgressIndicator(Modifier.fillMaxWidth()) }
            item { Text("Waiting for a result. Leaving may not stop the tool.") }
        }
        if (output != null) {
            item { Text("Result", style = MaterialTheme.typography.titleMedium) }
            items(output) { JsonBlock(it) }
        }
        (outcome as? Outcome.Failure)?.let { failure ->
            item { Text(visibleText(failure.message), color = MaterialTheme.colorScheme.error) }
        }
    }
    ReviewDialog(api, app, reviews)
}
