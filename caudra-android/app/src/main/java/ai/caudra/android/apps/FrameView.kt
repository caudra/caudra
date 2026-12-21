package ai.caudra.android.apps

import android.annotation.SuppressLint
import android.content.Context
import android.net.Uri
import android.webkit.CookieManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebMessage
import android.webkit.WebMessagePort
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.runBlocking
import okhttp3.Response
import java.util.concurrent.atomic.AtomicBoolean

private const val MAX_RESOURCE = 8L * 1024 * 1024
private const val DOCUMENT_PATH = "/apps/frame/window"
private const val CSP = "Content-Security-Policy"

private const val HOST = """<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1">
<style>body{margin:0}iframe{position:fixed;inset:0;width:100%;height:100%;border:0}</style>
<script>
addEventListener('message', function start(event) {
  if (event.source || event.ports.length !== 1) return;
  removeEventListener('message', start);
  const host = event.ports[0], frame = document.createElement('iframe');
  frame.sandbox = 'allow-scripts allow-forms';
  frame.referrerPolicy = 'no-referrer';
  let loaded = false, port;
  function close() { port?.close(); host.postMessage('closed'); }
  frame.onload = () => { if (loaded) close(); loaded = true; };
  addEventListener('message', e => {
    if (e.source !== frame.contentWindow || e.origin !== 'null') return;
    if (port) return close();
    if (e.ports.length !== 1 || e.data?.type !== 'caudra-app' || e.data.v !== 1 || e.data.kind !== 'ready') return;
    port = e.ports[0];
    port.onmessage = m => {
      try {
        const data = JSON.stringify(m.data);
        if (data && data.length <= $MAX_MESSAGE) host.postMessage(data);
        else close();
      } catch { close(); }
    };
    host.onmessage = m => port.postMessage(JSON.parse(m.data));
    host.postMessage('ready');
  });
  frame.src = '$DOCUMENT_PATH';
  document.body.appendChild(frame);
});
</script><body></body>"""

@SuppressLint("SetJavaScriptEnabled")
internal class FrameView(
    context: Context,
    private val api: AppsApi,
    private val ticket: FrameTicket,
    private val receive: (String) -> Unit,
    private val failed: () -> Unit,
) : FrameLayout(context) {
    private val requests = SupervisorJob()
    private val hosted = AtomicBoolean()
    private val redeemed = AtomicBoolean()
    private val document = ticket.origin + DOCUMENT_PATH
    @Volatile private var files: String? = null
    private var port: WebMessagePort? = null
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
        browser.setDownloadListener { _, _, _, _, _ -> fail() }
        CookieManager.getInstance().setAcceptThirdPartyCookies(browser, false)
        browser.webViewClient = object : WebViewClient() {
            override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest) = resource(request)

            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                if (!request.isForMainFrame && request.url.toString() == document && !redeemed.get()) return false
                fail()
                return true
            }

            override fun onPageFinished(view: WebView, url: String) {
                if (!requests.isActive || port != null || !hosted.get() || url != "${ticket.origin}/") return
                val pair = view.createWebMessageChannel()
                port = pair[0]
                pair[0].setWebMessageCallback(object : WebMessagePort.WebMessageCallback() {
                    override fun onMessage(sender: WebMessagePort, message: WebMessage) {
                        if (port !== sender) return
                        val text = message.data
                        if (text == null || text == "closed" || text.length > MAX_MESSAGE) fail() else receive(text)
                    }
                })
                view.postWebMessage(WebMessage("start", arrayOf(pair[1])), Uri.parse(ticket.origin))
            }

            override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                fail()
                return true
            }
        }
        addView(browser, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
        browser.loadUrl("${ticket.origin}/")
    }

    fun send(text: String) {
        try {
            port?.postMessage(WebMessage(text))
        } catch (_: IllegalStateException) {
            fail()
        }
    }

    private fun fail() {
        if (!requests.isActive) return
        close()
        failed()
    }

    fun close() {
        if (!requests.isActive) return
        requests.cancel()
        port?.close()
        port = null
        removeView(browser)
        browser.destroy()
    }

    private fun deny() = WebResourceResponse("text/plain", "utf-8", 403, "Forbidden", emptyMap(), null)

    private fun resource(request: WebResourceRequest): WebResourceResponse {
        if (!requests.isActive || request.method != "GET") return deny()
        val address = request.url.toString()
        if (request.isForMainFrame) {
            if (address != "${ticket.origin}/" || !hosted.compareAndSet(false, true)) return deny()
            return WebResourceResponse("text/html", "utf-8", 200, "OK", mapOf("Cache-Control" to "no-store"), HOST.byteInputStream())
        }
        val isDocument = address == document
        if (isDocument) {
            if (!redeemed.compareAndSet(false, true)) return deny()
        } else if (!allowedFile(files ?: return deny(), address)) return deny()
        val path = (if (isDocument) ticket.url else address).removePrefix(ticket.origin)
        val result = try {
            runBlocking(requests) {
                api.client.frameResource(api.server, ticket.origin, path) { response -> read(response, isDocument) }
            }
        } catch (_: Exception) {
            deny()
        }
        if (isDocument && result.statusCode != 200) post { fail() }
        return result
    }

    private fun read(response: Response, isDocument: Boolean): WebResourceResponse {
        if (!requests.isActive || response.code != 200) return deny()
        val type = response.header("Content-Type")?.substringBefore(';') ?: return deny()
        val policies = response.headers(CSP)
        val headers = mutableMapOf("Cache-Control" to "no-store", "Referrer-Policy" to "no-referrer", "X-Content-Type-Options" to "nosniff")
        if (isDocument) {
            if (type != "text/html") return deny()
            files = filesPrefix(ticket.origin, policies) ?: return deny()
        } else {
            if (type !in setOf("text/javascript", "application/javascript", "text/css")) return deny()
            if (response.header("Access-Control-Allow-Origin") == "*") headers["Access-Control-Allow-Origin"] = "*"
        }
        if (policies.isNotEmpty()) headers[CSP] = policies.joinToString(", ")
        val body = response.body ?: return deny()
        if (body.source().request(MAX_RESOURCE + 1) || !requests.isActive) return deny()
        return WebResourceResponse(type, "utf-8", 200, "OK", headers, body.bytes().inputStream())
    }
}
