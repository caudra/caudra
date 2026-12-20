package ai.caudra.android.chat

import android.annotation.SuppressLint
import android.content.Context
import android.net.Uri
import android.util.LruCache
import android.webkit.CookieManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebMessage
import android.webkit.WebMessagePort
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.remember
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.platform.LocalContext
import java.io.IOException
import kotlin.io.encoding.Base64
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject

internal const val DIAGRAM_LIMIT = 16 * 1024
private const val CACHE_BYTES = 8 * 1024 * 1024
private const val QUEUE_SIZE = 8
private const val DRAW_MS = 5000L
private const val IDLE_MS = 30_000L
private const val ORIGIN = "https://diagrams.invalid"
private const val PELE = "pele/dist/pele.global.js"
private const val PURIFY = "dompurify/dist/purify.min.js"
private const val RENDER = "diagram.js"
private const val HOST = """<!doctype html><meta charset="utf-8"><script src="/$PELE"></script><script src="/$PURIFY"></script><script src="/$RENDER"></script>"""
private val headers = mapOf(
    "Cache-Control" to "no-store",
    "X-Content-Type-Options" to "nosniff",
    "Content-Security-Policy" to "default-src 'none'; script-src 'self'; img-src blob:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
)
internal val LocalDiagrams = compositionLocalOf<Diagrams?> { null }
internal val LocalDiagramStream = compositionLocalOf { false }

internal data class Diagram(val source: String, val width: Int, val colors: Map<String, String>, val large: Boolean = false)

@Composable
internal fun rememberDiagrams(route: String): Diagrams {
    val context = LocalContext.current
    val diagrams = remember(context, route) { Diagrams(context) }
    DisposableEffect(diagrams) { onDispose { diagrams.close() } }
    return diagrams
}

internal class Diagrams(private val context: Context) {
    private class Request(val diagram: Diagram, val result: CompletableDeferred<ImageBitmap?>)

    private val cache = object : LruCache<Diagram, ImageBitmap>(CACHE_BYTES) {
        override fun sizeOf(key: Diagram, value: ImageBitmap) = value.width * value.height * 4 + key.source.length * 2
    }
    private val scope = CoroutineScope(Dispatchers.Main.immediate)
    private val requests = Channel<Request>(QUEUE_SIZE, onUndeliveredElement = { it.result.cancel() })
    private var renderer: Pele? = null

    init {
        scope.launch {
            var idle: Job? = null
            for (request in requests) {
                if (!request.result.isActive) continue
                idle?.cancel()
                val diagram = request.diagram
                try {
                    val image = cache.get(diagram) ?: render(diagram)?.also { if (!diagram.large) cache.put(diagram, it) }
                    request.result.complete(image)
                    idle = launch { delay(IDLE_MS); reset() }
                } catch (failure: CancellationException) {
                    request.result.cancel()
                    throw failure
                } catch (_: Exception) {
                    reset()
                    request.result.complete(null)
                }
            }
        }
    }

    suspend fun draw(diagram: Diagram): ImageBitmap? {
        if (diagram.source.isBlank() || diagram.source.length > DIAGRAM_LIMIT) return null
        cache.get(diagram)?.let { return it }
        val request = Request(diagram, CompletableDeferred())
        if (!requests.trySend(request).isSuccess) return null
        return try {
            request.result.await()
        } finally {
            request.result.cancel()
        }
    }

    private suspend fun render(diagram: Diagram): ImageBitmap? {
        val engine = renderer ?: Pele(context, ::reset).also { renderer = it }
        val data = withTimeoutOrNull(DRAW_MS) { engine.render(diagram) }
        if (data == null) reset()
        if (data.isNullOrEmpty()) return null
        return withContext(Dispatchers.Default) {
            require(data.length <= MAX_IMAGE_BYTES * 4 / 3)
            val png = Base64.decode(data)
            currentCoroutineContext().ensureActive()
            decodeImage(png)
        }
    }

    private fun reset() {
        renderer?.close()
        renderer = null
    }

    fun close() {
        scope.cancel()
        requests.cancel()
        reset()
        cache.evictAll()
    }
}

@SuppressLint("SetJavaScriptEnabled")
private class Pele(context: Context, gone: () -> Unit) {
    private val browser = WebView(context)
    private val ready = CompletableDeferred<WebMessagePort>()
    private val replies = Channel<String>(1)
    private var port: WebMessagePort? = null

    init {
        browser.settings.apply {
            javaScriptEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            blockNetworkLoads = true
            domStorageEnabled = false
            setGeolocationEnabled(false)
            setSupportMultipleWindows(true)
            cacheMode = WebSettings.LOAD_NO_CACHE
        }
        browser.isSaveEnabled = false
        CookieManager.getInstance().setAcceptThirdPartyCookies(browser, false)
        browser.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest) = true

            override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse {
                val address = request.url.toString()
                if (request.isForMainFrame && address == "$ORIGIN/") {
                    return WebResourceResponse("text/html", "utf-8", 200, "OK", headers, HOST.byteInputStream())
                }
                if (!request.isForMainFrame && (address == "$ORIGIN/$PELE" || address == "$ORIGIN/$PURIFY" || address == "$ORIGIN/$RENDER")) {
                    val data = context.assets.open(address.removePrefix("$ORIGIN/"))
                    return WebResourceResponse("text/javascript", "utf-8", 200, "OK", headers, data)
                }
                return WebResourceResponse("text/plain", "utf-8", 403, "Forbidden", emptyMap(), null)
            }

            override fun onPageFinished(view: WebView, url: String) {
                if (url != "$ORIGIN/" || port != null || ready.isCompleted) return
                val pair = view.createWebMessageChannel()
                port = pair[0]
                pair[0].setWebMessageCallback(object : WebMessagePort.WebMessageCallback() {
                    override fun onMessage(sender: WebMessagePort, message: WebMessage) {
                        if (port !== sender) return
                        if (!ready.isCompleted && message.data == "ready") ready.complete(sender)
                        else replies.trySend(message.data.orEmpty())
                    }
                })
                view.postWebMessage(WebMessage("start", arrayOf(pair[1])), Uri.parse(ORIGIN))
            }

            override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                ready.completeExceptionally(IOException())
                replies.close(IOException())
                gone()
                return true
            }
        }
        browser.loadUrl("$ORIGIN/")
    }

    suspend fun render(diagram: Diagram): String {
        val data = JSONObject().put("source", diagram.source).put("colors", JSONObject(diagram.colors))
            .put("width", diagram.width).put("large", diagram.large)
        ready.await().postMessage(WebMessage(data.toString()))
        return replies.receive()
    }

    fun close() {
        ready.cancel()
        replies.cancel()
        port?.close()
        port = null
        browser.destroy()
    }
}
