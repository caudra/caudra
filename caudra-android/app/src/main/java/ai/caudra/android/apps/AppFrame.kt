package ai.caudra.android.apps

import android.widget.FrameLayout
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject

private const val OPEN_FAILED = "Couldn’t open this app. Check your connection or use Tools."
private const val FRAME_CLOSED = "The app page closed. Open it again to continue."
private const val LOAD_TIMEOUT_MS = 30_000L

@Composable
internal fun AppFrame(api: AppsApi, app: AppSummary) {
    var failure by remember { mutableStateOf<String?>(null) }
    var attempt by remember { mutableIntStateOf(0) }
    val error = failure
    if (error != null) {
        AppNotice(error, retry = if (error == APP_CHANGED) null else ({ attempt++; failure = null }))
        return
    }
    key(api, app, attempt) {
        var ticket by remember { mutableStateOf<FrameTicket?>(null) }
        var mounted by remember { mutableStateOf(false) }
        LaunchedEffect(Unit) {
            val minted = try {
                api.open(app)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: RevisionChanged) {
                failure = APP_CHANGED
                return@LaunchedEffect
            } catch (_: Exception) {
                failure = OPEN_FAILED
                return@LaunchedEffect
            }
            try {
                ticket = minted
                awaitCancellation()
            } finally {
                withContext(NonCancellable) {
                    withTimeoutOrNull(5_000) { runCatching { api.release(app, minted) } }
                }
            }
        }
        if (!mounted) LaunchedEffect(Unit) {
            delay(LOAD_TIMEOUT_MS)
            failure = OPEN_FAILED
        }
        Box(Modifier.fillMaxSize()) {
            ticket?.let { grant ->
                FrameContent(api, app, grant, mounted = { mounted = true }, failed = { failure = it })
            }
            if (!mounted) Surface(Modifier.fillMaxSize()) {
                Box(contentAlignment = Alignment.Center) { CircularProgressIndicator() }
            }
        }
    }
}

@Composable
private fun FrameContent(
    api: AppsApi,
    app: AppSummary,
    ticket: FrameTicket,
    mounted: () -> Unit,
    failed: (String) -> Unit,
) {
    val scope = rememberCoroutineScope()
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val frame = remember { FrameCalls(api, app, ticket, scope, mounted, failed) }
    val dark = MaterialTheme.colorScheme.surface.luminance() < 0.5f
    LaunchedEffect(frame.ready, dark) {
        if (frame.ready) frame.send(envelope("theme").put("theme", if (dark) "dark" else "light"))
    }
    LaunchedEffect(frame.ready, api, app) {
        if (frame.ready) api.client.appClocks(api.server).map { clocks ->
            clocks[app.name]?.let { it.revision to it.clock }
        }.distinctUntilChanged().collect { change ->
            val (revision, clock) = change ?: return@collect
            if (revision != app.revision) frame.fail(APP_CHANGED)
            else clock?.let { frame.send(envelope("changed").put("clock", it)) }
        }
    }
    DisposableEffect(lifecycle) {
        val listener = LifecycleEventObserver { _, event -> if (event == Lifecycle.Event.ON_PAUSE) frame.close() }
        lifecycle.addObserver(listener)
        onDispose {
            lifecycle.removeObserver(listener)
            frame.close()
        }
    }
    Column(Modifier.fillMaxSize()) {
        frame.report?.let { report ->
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    "${app.name}: $report", Modifier.weight(1f).padding(12.dp),
                    maxLines = 3, color = MaterialTheme.colorScheme.error,
                )
                IconButton(onClick = { frame.report = null }) { Icon(Icons.Rounded.Close, "Dismiss app error") }
            }
        }
        AndroidView(
            factory = { context ->
                try {
                    FrameView(context, api, ticket, frame::receive) { frame.fail(FRAME_CLOSED) }.also { frame.view = it }
                } catch (_: RuntimeException) {
                    frame.fail("Android WebView is unavailable. Update it or use Tools.")
                    FrameLayout(context)
                }
            },
            modifier = Modifier.fillMaxSize(),
            onReset = null,
            onRelease = { frame.close() },
        )
    }
    ReviewDialog(api, app, frame.reviews)
}

private class FrameCalls(
    private val api: AppsApi,
    private val app: AppSummary,
    private val ticket: FrameTicket,
    private val scope: CoroutineScope,
    private val mounted: () -> Unit,
    private val failed: (String) -> Unit,
) {
    val reviews = Reviews()
    private val pending = mutableSetOf<Long>()
    var view: FrameView? = null
    var report by mutableStateOf<String?>(null)
    var ready by mutableStateOf(false)
        private set

    fun close() {
        scope.cancel()
        view?.close()
        view = null
    }

    fun fail(message: String) {
        close()
        failed(message)
    }

    fun send(message: JSONObject) {
        if (!scope.isActive) return
        val text = message.toString()
        if (text.length > MAX_MESSAGE) fail(FRAME_CLOSED) else view?.send(text)
    }

    fun receive(text: String) {
        if (!scope.isActive) return
        if (!ready && text == "ready") {
            ready = true
            return
        }
        val event = try {
            require(ready)
            frameEvent(readInput(text) as JSONObject, app, pending)
        } catch (_: Exception) {
            return fail(FRAME_CLOSED)
        }
        when (event) {
            FrameEvent.Mounted -> mounted()
            is FrameEvent.Error -> report = visibleText(event.message)
            is FrameEvent.Refused -> send(reply(event.id, event.failure))
            is FrameEvent.Call -> run(event)
            null -> Unit
        }
    }

    private fun run(event: FrameEvent.Call) {
        pending.add(event.id)
        scope.launch {
            val result = try {
                api.run(app, event.request, ticket.origin) { reviews.ask(event.request, it) }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: RevisionChanged) {
                return@launch fail(APP_CHANGED)
            } catch (_: Exception) {
                Outcome.Failure("unavailable", NO_RESULT)
            } finally {
                pending.remove(event.id)
            }
            send(reply(event.id, result))
        }
    }
}
