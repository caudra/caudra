package ai.caudra.android.network

import java.io.IOException
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.cancelChildren
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.selects.onTimeout
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.suspendCancellableCoroutine
import okhttp3.Call
import okhttp3.Callback
import okhttp3.Connection
import okhttp3.ConnectionPool
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import org.json.JSONException
import org.json.JSONObject

private val jsonType = "application/json".toMediaType()
private const val INVALID_REPLY = "The server returned an unreadable reply."
private const val INVALID_PROOF = "This address did not prove it belongs to the paired server."
private const val CONTROL_LIMIT = 64L * 1024
private const val CONFLICT_LIMIT = 1024L * 1024
private const val RESPONSE_LIMIT = 16L * 1024 * 1024
private const val SPARE_ROUTES = 4
internal const val HEAD_START_MS = 500L
private val ROUTE_LIFETIME = TimeUnit.SECONDS.toNanos(30)

class ServerError(val status: Int, val body: String) : IOException(when (status) {
    401 -> "Sign-in failed. Pair again with a new link."
    403 -> "The server refused this address. Check the allowed origins on the server."
    in 300..399 -> "Caudra refused a redirect to another address."
    else -> "The server returned HTTP $status."
})

internal fun json(text: String): JSONObject = try {
    JSONObject(text)
} catch (_: JSONException) {
    throw IOException(INVALID_REPLY)
}

internal fun requestAt(origin: String, path: String) = Request.Builder()
    .url(relativeUrl(origin, path)).header("Origin", origin).header("User-Agent", "Caudra Android")

internal fun JSONObject.payload() = toString().toRequestBody(jsonType)

internal fun transport() = OkHttpClient.Builder()
    .followRedirects(false).followSslRedirects(false).retryOnConnectionFailure(false)
    .readTimeout(45, TimeUnit.SECONDS).pingInterval(30, TimeUnit.SECONDS).build()

internal fun Response.text(limit: Long = RESPONSE_LIMIT): String {
    val source = body?.source() ?: return ""
    if (source.request(limit + 1)) throw IOException("The server reply is too large.")
    return source.readUtf8()
}

internal suspend fun <T> OkHttpClient.send(request: Request, read: (Response) -> T): T =
    suspendCancellableCoroutine { continuation ->
        val call = newCall(request)
        continuation.invokeOnCancellation { call.cancel() }
        call.enqueue(object : Callback {
            override fun onFailure(call: Call, e: IOException) = continuation.resumeWithException(e)

            override fun onResponse(call: Call, response: Response) {
                continuation.resumeWith(runCatching {
                    response.use {
                        if (!it.isSuccessful) {
                            val limit = if (it.code == 409) CONFLICT_LIMIT else CONTROL_LIMIT
                            throw ServerError(it.code, it.peekBody(limit).string())
                        }
                        read(it)
                    }
                })
            }
        })
    }

internal suspend fun OkHttpClient.login(link: PairingLink): Credentials {
    val body = JSONObject().put("code", link.code).put("pairing", true)
    val request = requestAt(link.origin, "/auth/login").post(body.payload()).build()
    return send(request) { Credentials.decode(json(it.text(CONTROL_LIMIT)), link.origin) }
}

/** A client whose next request goes to the server that proved itself at `origin`. One on plain HTTP is bound to a single
 * connection, so it carries one request at a time. */
internal class VerifiedRoute(val origin: String, val client: OkHttpClient) {
    val secure = origin.startsWith("https:")
    @Volatile var fresh = System.nanoTime()
}

/** The routes that proved themselves a moment ago, kept so that the next request needn't ask for proof again. */
internal class Routes {
    private val routes = ArrayDeque<VerifiedRoute>()

    @Synchronized fun take(origin: String): VerifiedRoute? {
        routes.removeAll { it.origin != origin || System.nanoTime() - it.fresh > ROUTE_LIFETIME }
        val route = routes.lastOrNull() ?: return null
        if (!route.secure) routes.remove(route)
        return route
    }

    @Synchronized fun shared(origin: String): VerifiedRoute? = routes.lastOrNull { it.secure && it.origin == origin }

    @Synchronized fun keep(route: VerifiedRoute) {
        if (route in routes) return
        if (!route.secure) route.fresh = System.nanoTime()
        routes.add(route)
        if (routes.size > SPARE_ROUTES) routes.removeFirst()
    }

    @Synchronized fun drop(route: VerifiedRoute) {
        routes.remove(route)
    }

    @Synchronized fun clear() {
        routes.forEach { it.client.connectionPool.evictAll() }
        routes.clear()
    }
}

/** Tries `origins` in order until one answers. The next one starts once the one before failed, or after [headStart] while that still runs. */
@OptIn(ExperimentalCoroutinesApi::class)
internal suspend fun <T> firstToAnswer(origins: List<String>, headStart: Long? = HEAD_START_MS, attempt: suspend (String) -> T): T = coroutineScope {
    val answers = Channel<Result<T>>(Channel.UNLIMITED)
    val waiting = ArrayDeque(origins)
    var running = 0
    var failure: IOException? = null
    while (running > 0 || waiting.isNotEmpty()) {
        waiting.removeFirstOrNull()?.let { origin ->
            running++
            launch { answers.send(try { Result.success(attempt(origin)) } catch (error: IOException) { Result.failure(error) }) }
        }
        val answer = select<Result<T>?> {
            answers.onReceive { it }
            if (waiting.isNotEmpty() && headStart != null) onTimeout(headStart) { null }
        } ?: continue
        running--
        answer.onSuccess {
            coroutineContext.cancelChildren()
            return@coroutineScope it
        }
        failure = failure ?: answer.exceptionOrNull() as IOException
    }
    throw failure ?: IOException(INVALID_PROOF)
}

internal suspend fun OkHttpClient.verify(credentials: Credentials, origin: String): VerifiedRoute {
    val nonce = Credentials.nonce()
    val request = requestAt(origin, "/auth/challenge").post(credentials.challenge(nonce).payload()).build()
    val secure = request.url.isHttps
    val probe = newBuilder().callTimeout(if (secure) 10L else 3L, TimeUnit.SECONDS)
    var proved: Connection? = null
    if (!secure) probe.connectionPool(ConnectionPool(1, ROUTE_LIFETIME, TimeUnit.NANOSECONDS)).addNetworkInterceptor { chain ->
        val connection = chain.connection() ?: throw IOException(INVALID_PROOF)
        if (proved == null) proved = connection else if (proved !== connection) throw IOException(INVALID_PROOF)
        chain.proceed(chain.request())
    }
    val proof = probe.build().send(request) { json(it.text(CONTROL_LIMIT)).optString("proof") }
    if (!credentials.proves(origin, nonce, proof)) throw IOException(INVALID_PROOF)
    return VerifiedRoute(origin, if (secure) this else probe.callTimeout(0, TimeUnit.SECONDS).build())
}
