package ai.caudra.android.chat

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.util.Base64
import android.view.View
import android.webkit.CookieManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebMessage
import android.webkit.WebMessagePort
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.webkit.WebViewRenderProcess
import android.webkit.WebViewRenderProcessClient
import android.widget.FrameLayout
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean

internal const val ARTIFACT_FRAME_MIN_HEIGHT = 200
internal const val ARTIFACT_FRAME_SVG_MIN_HEIGHT = 48
internal const val ARTIFACT_FRAME_MAX_HEIGHT = 1200
private const val ARTIFACT_HOST_SUFFIX = ".artifact.caudra.invalid"
private const val ARTIFACT_DOCUMENT_PATH = "/frame"
private const val ARTIFACT_CSP_HEADER = "Content-Security-Policy"
private const val ARTIFACT_OFFLINE_CSP = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; font-src data:; connect-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'"
private const val ARTIFACT_HOST_CSP = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; frame-src 'self'; connect-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
private const val ARTIFACT_READY = "ready"
private const val ARTIFACT_CLOSED = "closed"
private const val ARTIFACT_LIGHT = "light"
private const val ARTIFACT_DARK = "dark"
private const val ARTIFACT_THEME_COLORS = """{"light":{"background":"oklch(1 0 0)","foreground":"oklch(0.145 0 0)","muted":"oklch(0.97 0 0)","muted-foreground":"oklch(0.52 0 0)","primary":"oklch(0.205 0 0)","primary-foreground":"oklch(0.985 0 0)","border":"oklch(0.922 0 0)","accent":"oklch(0.97 0 0)","accent-foreground":"oklch(0.205 0 0)"},"dark":{"background":"oklch(0.145 0 0)","foreground":"oklch(0.985 0 0)","muted":"oklch(0.269 0 0)","muted-foreground":"oklch(0.708 0 0)","primary":"oklch(0.922 0 0)","primary-foreground":"oklch(0.205 0 0)","border":"oklch(1 0 0 / 10%)","accent":"oklch(0.269 0 0)","accent-foreground":"oklch(0.985 0 0)"}}"""

private fun hostPage(svg: Boolean, bytes: ByteArray): String {
    val size = if (svg) """<img id="size" alt="" src="data:image/svg+xml;base64,${Base64.encodeToString(bytes, Base64.NO_WRAP)}">""" else ""
    val min = if (svg) ARTIFACT_FRAME_SVG_MIN_HEIGHT else ARTIFACT_FRAME_MIN_HEIGHT
    return """<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1">
<style>html,body{margin:0;height:100%;overflow:hidden;background:transparent}iframe{display:block;width:100%;height:100%;border:0}#size{position:absolute;left:0;top:0;width:100%;height:auto;visibility:hidden;pointer-events:none}</style>
<body>$size<script>
(() => {
  const svg = $svg, min = $min, max = $ARTIFACT_FRAME_MAX_HEIGHT, colors = $ARTIFACT_THEME_COLORS;
  const frame = document.createElement('iframe');
  frame.title = svg ? 'SVG preview' : 'Interactive preview';
  let host, theme, loaded = false, wanted = 0, sent = 0, queued = false;
  frame.sandbox = svg ? '' : 'allow-scripts';
  frame.referrerPolicy = 'no-referrer';
  function flush() {
    queued = false;
    if (host && wanted && wanted !== sent) { sent = wanted; host.postMessage(String(wanted)); }
  }
  function report(height) {
    wanted = Math.min(max, Math.max(min, Math.ceil(height)));
    if (!queued) { queued = true; requestAnimationFrame(flush); }
  }
  function apply() {
    document.documentElement.style.colorScheme = theme;
    if (!svg && loaded) frame.contentWindow.postMessage({ type: 'caudra:theme', version: 1, theme, colors: colors[theme] }, '*');
  }
  frame.onload = () => {
    if (loaded) return host.postMessage('$ARTIFACT_CLOSED');
    loaded = true;
    apply();
    host.postMessage('$ARTIFACT_READY');
  };
  addEventListener('message', event => {
    const data = event.data;
    if (svg || !event.source || event.source !== frame.contentWindow || event.origin !== 'null' || !data || typeof data !== 'object' ||
        Object.keys(data).sort().join() !== 'height,type,version' || data.type !== 'caudra:height' || data.version !== 1 ||
        typeof data.height !== 'number' || !Number.isFinite(data.height) || data.height <= 0) return;
    report(data.height);
  });
  addEventListener('message', function start(event) {
    if (event.source || event.ports.length !== 1 || (event.data !== '$ARTIFACT_LIGHT' && event.data !== '$ARTIFACT_DARK')) return;
    removeEventListener('message', start);
    host = event.ports[0];
    theme = event.data;
    apply();
    host.onmessage = message => {
      if (message.data !== '$ARTIFACT_LIGHT' && message.data !== '$ARTIFACT_DARK') return;
      theme = message.data;
      apply();
    };
    if (svg) {
      const image = document.getElementById('size');
      new ResizeObserver(() => {
        const height = image.getBoundingClientRect().height;
        if (image.complete && height > 0) report(height);
      }).observe(image);
    }
    frame.src = '$ARTIFACT_DOCUMENT_PATH';
    document.body.appendChild(frame);
  });
})();
</script></body>"""
}

@SuppressLint("SetJavaScriptEnabled")
internal class ArtifactFrame(
    context: Context,
    private val bytes: ByteArray,
    private val svg: Boolean,
    private var dark: Boolean,
    private val height: (Int) -> Unit,
    private val failed: () -> Unit,
) : FrameLayout(context) {
    private val origin = "https://${UUID.randomUUID()}$ARTIFACT_HOST_SUFFIX"
    private val top = "$origin/"
    private val document = origin + ARTIFACT_DOCUMENT_PATH
    private val hosted = AtomicBoolean()
    private val served = AtomicBoolean()
    @Volatile private var open = true
    private var port: WebMessagePort? = null
    private var loaded = false
    private var onReady: (() -> Unit)? = null
    private val browser = WebView(context)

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
        browser.setBackgroundColor(Color.TRANSPARENT)
        browser.overScrollMode = View.OVER_SCROLL_NEVER
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) browser.importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        browser.setDownloadListener { _, _, _, _, _ -> }
        CookieManager.getInstance().setAcceptThirdPartyCookies(browser, false)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            browser.setWebViewRenderProcessClient(object : WebViewRenderProcessClient() {
                override fun onRenderProcessUnresponsive(view: WebView, renderer: WebViewRenderProcess?) {
                    renderer?.terminate()
                }

                override fun onRenderProcessResponsive(view: WebView, renderer: WebViewRenderProcess?) = Unit
            })
        }
        browser.webViewClient = object : WebViewClient() {
            override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest) = resource(request)

            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                if (!request.isForMainFrame && request.url.toString() == document && !served.get()) return false
                if (request.isForMainFrame) post { fail() }
                return true
            }

            override fun onPageFinished(view: WebView, url: String) {
                if (open && port == null && hosted.get() && url == top) start(view)
            }

            override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                fail()
                return true
            }
        }
        addView(browser, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
        if (bytes.isEmpty() || bytes.size > MAX_ARTIFACT_BYTES) post { fail() } else browser.loadUrl(top)
    }

    fun ready(callback: () -> Unit) {
        if (loaded) callback() else onReady = callback
    }

    fun theme(dark: Boolean) {
        if (!open || this.dark == dark) return
        this.dark = dark
        try {
            port?.postMessage(WebMessage(themeName()))
        } catch (_: IllegalStateException) {
            fail()
        }
    }

    fun close() {
        if (!open) return
        open = false
        onReady = null
        port?.close()
        port = null
        browser.stopLoading()
        removeView(browser)
        browser.destroy()
    }

    private fun themeName() = if (dark) ARTIFACT_DARK else ARTIFACT_LIGHT

    private fun fail() {
        if (!open) return
        close()
        failed()
    }

    private fun start(view: WebView) {
        val pair = view.createWebMessageChannel()
        port = pair[0]
        pair[0].setWebMessageCallback(object : WebMessagePort.WebMessageCallback() {
            override fun onMessage(sender: WebMessagePort, message: WebMessage) {
                if (open && port === sender) receive(message.data)
            }
        })
        view.postWebMessage(WebMessage(themeName(), arrayOf(pair[1])), Uri.parse(origin))
    }

    private fun receive(text: String?) {
        when (text) {
            ARTIFACT_READY -> if (!loaded) {
                loaded = true
                onReady?.invoke()
                onReady = null
            }
            ARTIFACT_CLOSED -> fail()
            else -> {
                val minimum = if (svg) ARTIFACT_FRAME_SVG_MIN_HEIGHT else ARTIFACT_FRAME_MIN_HEIGHT
                val value = text?.toIntOrNull()?.takeIf { it in minimum..ARTIFACT_FRAME_MAX_HEIGHT } ?: return fail()
                height(value)
            }
        }
    }

    private fun deny() = WebResourceResponse("text/plain", "utf-8", 403, "Forbidden", emptyMap(), null)

    private fun respond(type: String, body: ByteArray, policy: String) = WebResourceResponse(
        type, "utf-8", 200, "OK",
        mapOf(
            ARTIFACT_CSP_HEADER to policy,
            "Cache-Control" to "no-store",
            "Referrer-Policy" to "no-referrer",
            "X-Content-Type-Options" to "nosniff",
        ),
        body.inputStream(),
    )

    private fun resource(request: WebResourceRequest): WebResourceResponse {
        if (!open || request.method != "GET") return deny()
        val address = request.url.toString()
        return when {
            request.isForMainFrame ->
                if (address == top && hosted.compareAndSet(false, true)) respond("text/html", hostPage(svg, bytes).toByteArray(), ARTIFACT_HOST_CSP)
                else deny()
            address == document && served.compareAndSet(false, true) ->
                respond(if (svg) "image/svg+xml" else "text/html", bytes, "${if (svg) SVG_CSP else HTML_CSP}, $ARTIFACT_OFFLINE_CSP")
            else -> deny()
        }
    }
}
