package ai.caudra.appframe

import android.annotation.SuppressLint
import android.content.Context
import android.net.Uri
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebMessage
import android.webkit.WebMessagePort
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import expo.modules.kotlin.AppContext
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import expo.modules.kotlin.viewevent.EventDispatcher
import expo.modules.kotlin.views.ExpoView
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.OkHttpClient
import okhttp3.Request
import java.io.ByteArrayInputStream
import java.io.IOException
import java.util.concurrent.atomic.AtomicBoolean

private const val MAX_MESSAGE = 300000
private const val MAX_RESOURCE = 8L * 1024 * 1024
private val ticketPath = Regex("/apps/frame/[A-Za-z0-9_-]+")
private val capability = Regex("/apps/files/[A-Za-z0-9_-]+/")
private val asset = Regex("(app|runtime)/[A-Za-z0-9_./-]+\\.(js|mjs|css)")
private const val HOST = """<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1"><style>body{margin:0}iframe{position:fixed;inset:0;width:100%;height:100%;border:0}</style>
<script>
addEventListener('message', function start(event) {
  if (event.source || event.ports.length !== 1) return;
  removeEventListener('message', start);
  const host = event.ports[0], frame = document.createElement('iframe');
  frame.sandbox = 'allow-scripts allow-forms';
  frame.referrerPolicy = 'no-referrer';
  let loaded = false;
  frame.onload = () => {
    if (loaded) { port?.close(); host.postMessage('closed'); }
    loaded = true;
  };
  let port;
  addEventListener('message', e => {
    if (e.source !== frame.contentWindow || e.origin !== 'null') return;
    if (port) { port.close(); host.postMessage('closed'); return; }
    if (e.ports.length !== 1 || e.data?.type !== 'caudra-app' || e.data.v !== 1 || e.data.kind !== 'ready') return;
    port = e.ports[0];
    port.onmessage = m => {
      try {
        const data = JSON.stringify(m.data);
        if (data && data.length <= 300000) host.postMessage(data);
        else host.postMessage('closed');
      } catch { host.postMessage('closed'); }
    };
    host.onmessage = m => port.postMessage(JSON.parse(m.data));
    host.postMessage('ready');
  });
  frame.src = event.data;
  document.body.appendChild(frame);
});
</script><body></body>"""

class AppFrameModule : Module() {
  override fun definition() = ModuleDefinition {
    Name("CaudraAppFrame")
    View(AppFrameView::class) {
      Events("onFrameMessage")
      Prop("ticket") { view: AppFrameView, ticket: String -> view.start(ticket) }
      AsyncFunction("send") { view: AppFrameView, text: String -> view.send(text) }
      AsyncFunction("revoke") { view: AppFrameView -> view.close() }
      OnViewDestroys { view: AppFrameView -> view.close() }
    }
  }
}

private class FrameResources(private val ticket: String, private val origin: String) : WebViewClient() {
  private val http = OkHttpClient.Builder().followRedirects(false).followSslRedirects(false).build()
  private val redeemed = AtomicBoolean()
  private val hosted = AtomicBoolean()
  @Volatile private var files: String? = null
  @Volatile private var closed = false

  fun close() {
    closed = true
    http.dispatcher.cancelAll()
  }

  override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean =
    request.isForMainFrame || request.url.toString() != ticket || redeemed.get()

  private fun deny() = WebResourceResponse("text/plain", "utf-8", 403, "Forbidden", emptyMap(), ByteArrayInputStream(ByteArray(0)))

  override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse {
    if (closed || request.method != "GET") return deny()
    val url = request.url.toString()
    if (request.isForMainFrame) {
      if (url != "$origin/" || !hosted.compareAndSet(false, true)) return deny()
      return WebResourceResponse("text/html", "utf-8", 200, "OK", mapOf("Cache-Control" to "no-store"), HOST.byteInputStream())
    }
    val document = url == ticket
    if (document) {
      if (!redeemed.compareAndSet(false, true)) return deny()
    } else {
      val prefix = files ?: return deny()
      if (!url.startsWith(prefix) || !asset.matches(url.removePrefix(prefix)) || url.contains("/../") || url.contains("/./")) return deny()
    }
    try {
      http.newCall(Request.Builder().url(url).build()).execute().use { response ->
        if (closed || response.code != 200) return deny()
        val type = response.header("Content-Type")?.substringBefore(';') ?: return deny()
        val policies = response.headers("Content-Security-Policy")
        val body = response.body ?: return deny()
        if (document) {
          if (type != "text/html" || policies.none { it.contains("sandbox allow-scripts allow-forms") && it.contains("connect-src 'none'") }) return deny()
          val path = capability.find(policies.joinToString())?.value ?: return deny()
          files = origin + path
        } else if (type !in setOf("application/javascript", "text/javascript", "text/css")) return deny()
        val headers = mutableMapOf("Cache-Control" to "no-store", "Referrer-Policy" to "no-referrer", "X-Content-Type-Options" to "nosniff")
        if (policies.isNotEmpty()) headers["Content-Security-Policy"] = policies.joinToString(", ")
        if (!document && response.header("Access-Control-Allow-Origin") == "*") headers["Access-Control-Allow-Origin"] = "*"
        if (body.source().request(MAX_RESOURCE + 1) || closed) return deny()
        return WebResourceResponse(type, "utf-8", 200, "OK", headers, body.bytes().inputStream())
      }
    } catch (_: IOException) {
      return deny()
    }
  }
}

@SuppressLint("SetJavaScriptEnabled")
class AppFrameView(context: Context, appContext: AppContext) : ExpoView(context, appContext) {
  override val shouldUseAndroidLayout = true
  private val onFrameMessage by EventDispatcher()
  private var port: WebMessagePort? = null
  private var resourcesClient: FrameResources? = null
  private var browser: WebView? = null

  fun start(ticket: String) {
    if (browser != null) return
    val url = ticket.toHttpUrlOrNull() ?: return
    if (!ticketPath.matches(url.encodedPath) || url.username.isNotEmpty() || url.password.isNotEmpty() || url.query != null || url.fragment != null) return
    val origin = url.newBuilder().encodedPath("/").build().toString().dropLast(1)
    val client = FrameResources(ticket, origin)
    resourcesClient = client
    val web = WebView(context)
    browser = web
    web.settings.apply {
      javaScriptEnabled = true
      allowFileAccess = false
      allowContentAccess = false
      blockNetworkLoads = true
      domStorageEnabled = false
      setGeolocationEnabled(false)
      setSupportMultipleWindows(true)
      cacheMode = WebSettings.LOAD_NO_CACHE
    }
    web.webViewClient = object : WebViewClient() {
      override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest) = client.shouldInterceptRequest(view, request)
      override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
        if (!client.shouldOverrideUrlLoading(view, request)) return false
        fail(view)
        return true
      }

      override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
        fail(view)
        return true
      }

      override fun onPageFinished(view: WebView, address: String) {
        if (browser !== view || port != null || address != "$origin/") return
        val pair = view.createWebMessageChannel()
        port = pair[0]
        pair[0].setWebMessageCallback(object : WebMessagePort.WebMessageCallback() {
          override fun onMessage(sender: WebMessagePort, message: WebMessage) {
            val text = message.data ?: return
            if (port !== sender) return
            if (text == "closed" || text.length > MAX_MESSAGE) fail(view)
            else onFrameMessage(mapOf("text" to text))
          }
        })
        view.postWebMessage(WebMessage(ticket, arrayOf(pair[1])), Uri.parse(origin))
      }
    }
    addView(web, LayoutParams(-1, -1))
    web.loadUrl("$origin/")
  }

  fun send(text: String) { port?.postMessage(WebMessage(text)) }

  private fun fail(view: WebView) {
    if (browser !== view) return
    close()
    onFrameMessage(mapOf("text" to "closed"))
  }

  fun close() {
    resourcesClient?.close()
    resourcesClient = null
    port?.close()
    port = null
    browser?.let { removeView(it); it.destroy() }
    browser = null
  }
}
