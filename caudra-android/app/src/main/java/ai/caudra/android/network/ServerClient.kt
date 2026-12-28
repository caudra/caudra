package ai.caudra.android.network

import android.content.Context
import java.io.File
import java.io.IOException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.asExecutor
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.RequestBody
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.BufferedSink
import okio.ByteString
import okio.source
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

private const val TICKET_PREFIX = "caudra.ticket."
private const val NO_SERVER = "This server is no longer paired."
private const val NETWORK_CHANGED = "The connection changed. Try again."
private const val NEW_TICKET = "Open the connection with a fresh ticket."
private const val FIRST_BACKOFF_MS = 500L
private const val MAX_BACKOFF_MS = 30_000L
private const val ACP_TICKET = "/api/acp/ticket"
private val nodeTicket = Regex("/api/n/[^/]+/(?:terminals/[0-9]+|incognito)/ticket")
private val ticketLifetime = TimeUnit.MINUTES.toNanos(1)

/** Whether a request may be sent twice, in case the connection it was first sent on had died unnoticed. */
private fun repeatable(method: String, path: String) = method == "GET" || (method == "POST" && (path == ACP_TICKET || nodeTicket.matches(path)))

private class Ticket(val server: String, val origin: String, val socketPath: String, val issued: Long = System.nanoTime())

internal data class AppClock(val revision: String?, val clock: Long?, val activity: Long? = null, val health: Long? = null)

private fun appEntry(row: JSONObject): Pair<String, AppClock> {
    val app = row.get("app") as? String ?: throw JSONException("app")
    val revision = when (val value = row.get("revision")) {
        JSONObject.NULL -> null
        is String -> value
        else -> throw JSONException("revision")
    }
    val clock = when (val value = row.get("state_clock")) {
        JSONObject.NULL -> null
        is Number -> value.toLong()
        else -> throw JSONException("state_clock")
    }
    return app to AppClock(revision, clock, (row.opt("activity_clock") as? Number)?.toLong(), (row.opt("health_clock") as? Number)?.toLong())
}

/** How a server is reached until the network changes. The first request finds its address while the others wait for it. */
private class Reach {
    val search = Mutex()
    val routes = Routes()
    @Volatile var searched = false
}

private class Generation(@Volatile var active: Boolean = true) {
    val http = transport().newBuilder().addInterceptor { chain ->
        checkActive()
        chain.proceed(chain.request())
    }.build()
    val tickets = mutableMapOf<String, Ticket>()
    val sockets = mutableSetOf<WebSocket>()
    val states = mutableMapOf<String, SessionStates>()
    private val reaches = mutableMapOf<String, Reach>()

    @Synchronized fun reach(server: Server) = reaches.getOrPut(server.id) { Reach() }

    @Synchronized fun close() = reaches.values.forEach { it.routes.clear() }

    fun checkActive() {
        if (!active) throw IOException(NETWORK_CHANGED)
    }
}

class ServerClient internal constructor(private val store: ServerStore, private val onForgot: (Server) -> Unit = {}) {
    constructor(context: Context, onForgot: (Server) -> Unit) : this(context.vault, onForgot)

    private val records get() = store.read()
    private val clocks = mutableMapOf<String, MutableStateFlow<Map<String, AppClock>>>()
    private val computers = mutableMapOf<String, MutableStateFlow<Map<String, Long>>>()
    private val spaces = mutableMapOf<String, MutableStateFlow<Long?>>()
    @Volatile private var generation = Generation()

    @Synchronized fun servers(): List<Server> = records.map { it.server }

    @Synchronized internal fun lastOrigin(server: Server): String? = try {
        credentials(server).last
    } catch (_: IOException) {
        null
    }

    @Synchronized internal fun appClocks(server: Server): StateFlow<Map<String, AppClock>> =
        clocks.getOrPut(server.id) { MutableStateFlow(emptyMap()) }

    /** By machine, a number that moves whenever its computers, or Caudra in them, may have changed. */
    @Synchronized internal fun computerClocks(server: Server): StateFlow<Map<String, Long>> =
        computers.getOrPut(server.id) { MutableStateFlow(emptyMap()) }

    /** The revision of the hub's spaces, 0 on an open stream that named none, and null without a stream. */
    @Synchronized internal fun spacesRevision(server: Server): StateFlow<Long?> =
        spaces.getOrPut(server.id) { MutableStateFlow(null) }

    private fun updateSpaces(epoch: Generation, server: Server, revision: Long?) = synchronized(this) {
        epoch.checkActive()
        spaces.getOrPut(server.id) { MutableStateFlow(null) }.value = revision
    }

    private fun updateComputers(epoch: Generation, server: Server, data: String) {
        val (node, clock) = try {
            JSONObject(data).let { it.getString("node") to it.getLong("clock") }
        } catch (_: JSONException) {
            return
        }
        synchronized(this) {
            epoch.checkActive()
            computers.getOrPut(server.id) { MutableStateFlow(emptyMap()) }.update { it + (node to clock) }
        }
    }

    private fun updateApps(epoch: Generation, server: Server, name: String, data: String) {
        val changes = try {
            if (name == "apps_changed") mapOf(appEntry(JSONObject(data))) else {
                val rows = JSONArray(data)
                (0 until rows.length()).associate { appEntry(rows.getJSONObject(it)) }
            }
        } catch (_: JSONException) {
            return
        }
        synchronized(this) {
            epoch.checkActive()
            val flow = clocks.getOrPut(server.id) { MutableStateFlow(emptyMap()) }
            flow.value = if (name == "apps") changes else flow.value + changes
        }
    }

    @Synchronized private fun credentials(server: Server) =
        records.firstOrNull { it.server.id == server.id } ?: throw IOException(NO_SERVER)

    private fun replace(id: String, next: Credentials?) {
        val saved = listOfNotNull(next) + records.filterNot { it.server.id == id }
        store.write(saved)
    }

    @Synchronized fun forget(server: Server) {
        reset()
        replace(server.id, null)
        clocks.remove(server.id)
        computers.remove(server.id)
        spaces.remove(server.id)
        onForgot(server)
    }

    @Synchronized fun suspendNetwork() = invalidate(false)

    @Synchronized fun resumeNetwork() {
        if (!generation.active) generation = Generation()
    }

    @Synchronized fun reset() = invalidate(generation.active)

    private fun invalidate(active: Boolean) {
        val old = generation
        old.active = false
        generation = Generation(active)
        clocks.values.forEach { it.value = emptyMap() }
        computers.values.forEach { it.value = emptyMap() }
        spaces.values.forEach { it.value = null }
        val sockets = old.sockets.toList()
        Dispatchers.IO.asExecutor().execute {
            old.http.dispatcher.cancelAll()
            sockets.forEach { it.cancel() }
            old.http.connectionPool.evictAll()
            old.close()
        }
    }

    suspend fun pair(link: String): Server {
        val epoch = generation
        epoch.checkActive()
        return withContext(Dispatchers.IO) { pair(epoch, link) }
    }

    private suspend fun pair(epoch: Generation, link: String): Server {
        val signed = epoch.http.login(pairingLink(link))
        val route = epoch.http.verify(signed, signed.last)
        val info = route.client.send(requestAt(route.origin, "/api/info")
            .header("Authorization", "Bearer ${signed.token}").build()) { json(it.text()) }
        val name = sequenceOf("name", "host").mapNotNull { info.opt(it) as? String }
            .firstOrNull { it.isNotBlank() } ?: signed.server.name
        val addresses = try {
            val verified = epoch.http.verify(signed, signed.last)
            verified.client.send(requestAt(verified.origin, "/api/addresses")
                .header("Authorization", "Bearer ${signed.token}").build()) {
                json(it.text()).optJSONArray("addresses")?.let { rows -> routes(rows, signed.last) }
            }
        } catch (error: IOException) {
            if (error is ServerError && error.status == 401) throw error
            null
        }
        val paired = signed.at(signed.last, name, addresses ?: signed.addresses)
        currentCoroutineContext().ensureActive()
        synchronized(this@ServerClient) {
            epoch.checkActive()
            if (records.any { it.server.id == paired.server.id }) reset()
            replace(paired.server.id, paired)
        }
        return paired.server
    }

    private suspend fun pick(epoch: Generation, pair: Credentials, expectedOrigin: String?): VerifiedRoute {
        if (expectedOrigin != null) {
            if (expectedOrigin != pair.last) throw IOException(NETWORK_CHANGED)
            return epoch.http.verify(pair, expectedOrigin).also { settle(epoch, pair.server, it.origin, expected = true) }
        }
        val reach = epoch.reach(pair.server)
        if (!reach.searched) reach.search.withLock {
            if (!reach.searched) try {
                return search(epoch, pair.server).also { if (it.secure) reach.routes.keep(it) }
            } finally {
                reach.searched = true
            }
            reach.routes.shared(credentials(pair.server).last)?.let { return it }
        }
        return search(epoch, pair.server, null)
    }

    private suspend fun search(epoch: Generation, server: Server, headStart: Long? = HEAD_START_MS): VerifiedRoute {
        epoch.checkActive()
        val pair = credentials(server)
        return firstToAnswer((listOf(pair.last) + pair.addresses).distinct(), headStart) { epoch.http.verify(pair, it) }
            .also { settle(epoch, server, it.origin) }
    }

    @Synchronized private fun settle(epoch: Generation, server: Server, origin: String, expected: Boolean = false) {
        epoch.checkActive()
        val latest = credentials(server)
        if (latest.last == origin) return
        if (expected) throw IOException(NETWORK_CHANGED)
        replace(server.id, latest.at(origin))
    }

    suspend fun origin(server: Server): String = pick(generation, credentials(server), null).origin

    internal suspend fun pushBinding(server: Server): String? {
        val pair = credentials(server)
        if (!pair.last.startsWith("https://")) return null
        val route = pick(generation, pair, pair.last)
        return pair.encode().getJSONObject("pairing").put("origin", route.origin).put("token", pair.token).toString()
    }

    internal suspend fun <T> frameResource(
        server: Server, origin: String, path: String, read: (Response) -> T,
    ): T {
        val epoch = generation
        val route = pick(epoch, credentials(server), origin)
        val resource = route.client.send(requestAt(origin, path).build(), read)
        epoch.checkActive()
        return resource
    }

    private suspend fun <T> authorized(
        epoch: Generation, server: Server, method: String, path: String, body: JSONObject? = null,
        expectedOrigin: String? = null, binary: RequestBody? = null, readSeconds: Long? = null, ifMatch: Long? = null,
        stream: Boolean = false, read: (Response) -> T,
    ): T = withContext(Dispatchers.IO) {
        val pair = credentials(server)
        val routes = epoch.reach(server).routes
        val payload = binary ?: body?.payload() ?: if (method in listOf("POST", "PUT", "PATCH")) "".toRequestBody() else null
        val answered = AtomicBoolean()
        suspend fun send(route: VerifiedRoute): T {
            val request = requestAt(route.origin, path).header("Authorization", "Bearer ${pair.token}")
                .apply { if (ifMatch != null) header("If-Match", "\"$ifMatch\"") }.method(method, payload).build()
            val http = readSeconds?.let { route.client.newBuilder().readTimeout(it, TimeUnit.SECONDS).build() } ?: route.client
            return try {
                http.send(request) {
                    answered.set(true)
                    read(it)
                }
            } catch (error: ServerError) {
                synchronized(this@ServerClient) {
                    epoch.checkActive()
                    if (error.status == 401) forget(server)
                }
                throw error
            }.also { if (!stream) routes.keep(route) }
        }
        val kept = if (repeatable(method, path) && (expectedOrigin == null || expectedOrigin == pair.last)) routes.take(pair.last) else null
        if (kept != null) try {
            return@withContext send(kept)
        } catch (error: IOException) {
            routes.drop(kept)
            epoch.checkActive()
            if (error is ServerError || answered.get()) throw error
        }
        send(pick(epoch, pair, expectedOrigin))
    }.also { epoch.checkActive() }

    internal suspend fun <T> readResource(server: Server, path: String, read: (Response) -> T): T =
        authorized(generation, server, "GET", path, read = read)

    internal suspend fun upload(server: Server, path: String, file: File, size: Long) {
        val body = object : RequestBody() {
            override fun isOneShot() = true
            override fun contentType() = "application/octet-stream".toMediaType()
            override fun contentLength() = size
            override fun writeTo(sink: BufferedSink) {
                if (!file.isFile || file.length() != size) throw IOException("The shared file changed.")
                file.source().use { sink.writeAll(it) }
            }
        }
        authorized(generation, server, "PUT", path, binary = body) { response ->
            if (response.code != 201 || json(response.text()).optLong("bytes", -1) != size) throw IOException("Upload not confirmed.")
        }
    }

    internal suspend fun createWorktree(server: Server, path: String, body: JSONObject): String =
        authorized(generation, server, "POST", path, body) { response ->
            if (response.code != 201) throw IOException("Unexpected worktree response.")
            response.text()
        }

    /** `readSeconds` is how long the server may stay silent, for a call it answers late, and `ifMatch` the revision a change was made from. */
    suspend fun request(
        server: Server, method: String, path: String, body: JSONObject? = null, expectedOrigin: String? = null, readSeconds: Long? = null,
        ifMatch: Long? = null,
    ): String = request(generation, server, method, path, body, expectedOrigin, readSeconds, ifMatch)

    private suspend fun request(
        epoch: Generation, server: Server, method: String, path: String, body: JSONObject? = null, expectedOrigin: String? = null,
        readSeconds: Long? = null, ifMatch: Long? = null,
    ): String {
        return authorized(epoch, server, method, path, body, expectedOrigin, readSeconds = readSeconds, ifMatch = ifMatch) { response ->
            val text = response.text()
            val route = response.request.url.encodedPath
            if (method == "POST" && (route == ACP_TICKET || nodeTicket.matches(route))) {
                val socketPath = if (route == ACP_TICKET) "/api/acp" else route.removeSuffix("ticket") + "connect"
                val value = (json(text).opt("ticket") as? String)?.takeIf(String::isNotBlank) ?: throw IOException(NEW_TICKET)
                synchronized(this) {
                    epoch.checkActive()
                    val ticket = Ticket(server.id, response.request.header("Origin")!!, socketPath)
                    epoch.tickets.values.removeAll { ticket.issued - it.issued > ticketLifetime }
                    epoch.tickets[value] = ticket
                }
            }
            text
        }
    }

    suspend fun socket(server: Server, path: String, protocols: List<String>, listener: WebSocketListener): WebSocket {
        currentCoroutineContext().ensureActive()
        val value = protocols.singleOrNull { it.startsWith(TICKET_PREFIX) }?.removePrefix(TICKET_PREFIX)
            ?: throw IOException(NEW_TICKET)
        return synchronized(this) {
            val epoch = generation
            epoch.checkActive()
            val ticket = epoch.tickets.remove(value) ?: throw IOException(NEW_TICKET)
            if (ticket.server != server.id || ticket.origin != credentials(server).last ||
                ticket.socketPath != path.substringBefore('?') || System.nanoTime() - ticket.issued > ticketLifetime
            ) throw IOException(NEW_TICKET)
            val request = requestAt(ticket.origin, path)
                .header("Sec-WebSocket-Protocol", protocols.joinToString(", ")).build()
            epoch.http.newWebSocket(request, object : WebSocketListener() {
                override fun onOpen(webSocket: WebSocket, response: Response) {
                    if (epoch.active) listener.onOpen(webSocket, response) else webSocket.cancel()
                }

                override fun onMessage(webSocket: WebSocket, text: String) {
                    if (epoch.active) listener.onMessage(webSocket, text)
                }

                override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                    if (epoch.active) listener.onMessage(webSocket, bytes)
                }

                override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                    listener.onClosing(webSocket, code, reason)
                    webSocket.close(1000, null)
                }

                override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                    synchronized(this@ServerClient) { epoch.sockets.remove(webSocket) }
                    listener.onClosed(webSocket, code, reason)
                }

                override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                    synchronized(this@ServerClient) { epoch.sockets.remove(webSocket) }
                    listener.onFailure(webSocket, t, response)
                }
            }).also { epoch.sockets.add(it) }
        }
    }

    private suspend fun listing(epoch: Generation, server: Server, archived: Boolean = false, hub: (List<Session>) -> Unit = {}) = coroutineScope {
        suspend fun list(node: String, label: String): List<Session> {
            val ticket = json(request(epoch, server, "POST", ACP_TICKET)).getString("ticket")
            epoch.checkActive()
            return listSessions(server, node, label, ticket, archived)
        }

        val local = async { list("self", server.name).also(hub) }
        var host: String? = null
        var online = false
        val remote = linkedSessions({ request(epoch, server, "GET", "/api/nodes") }, { node, active ->
            host = node
            online = active
        }, ::list)
        SessionListing(local.await() + remote.rows, host, online, remote.silent).also { epoch.checkActive() }
    }

    suspend fun archived(server: Server): List<Session> = listing(generation, server, archived = true).rows

    /** Reads the list of an open [updates] once more. False where it isn't live, so that only starting over helps. */
    @Synchronized fun relist(server: Server): Boolean = generation.states[server.id]?.relist() == true

    /** Follows the sessions of `server`, starting from the rows on screen in `before`. */
    fun updates(server: Server, before: List<Session> = emptyList()): Flow<SessionFeed> = channelFlow {
        val epoch = generation
        val states = SessionStates(before)
        synchronized(this@ServerClient) {
            epoch.checkActive()
            epoch.states[server.id] = states
        }
        val observer = launch(Dispatchers.IO) {
            states.watch({ hub -> listing(epoch, server, hub = hub) }) { feed ->
                if (epoch.active && isActive) trySend(feed)
            }
        }
        var backoff = FIRST_BACKOFF_MS
        try {
            while (isActive && epoch.active) {
                val renew = try {
                    updateSpaces(epoch, server, null)
                    authorized(epoch, server, "GET", "/api/events", stream = true) { response ->
                        updateSpaces(epoch, server, 0)
                        readEvents(response.body!!.source()) { name, data ->
                            epoch.checkActive()
                            ensureActive()
                            when (name) {
                                "apps", "apps_changed" -> updateApps(epoch, server, name, data)
                                "computers" -> updateComputers(epoch, server, data)
                                "spaces" -> {
                                    updateSpaces(epoch, server, json(data).optLong("revision"))
                                    states.accept(name, data)
                                }
                                else -> states.accept(name, data)
                            }
                            backoff = FIRST_BACKOFF_MS
                        }
                    }
                } catch (_: IOException) {
                    false
                }
                if (!epoch.active) break
                states.disconnected()
                if (renew) continue
                delay(backoff)
                backoff = (backoff * 2).coerceAtMost(MAX_BACKOFF_MS)
            }
        } finally {
            observer.cancel()
            synchronized(this@ServerClient) { epoch.states.remove(server.id, states) }
            if (!epoch.active && isActive) trySend(SessionFeed(null, false, 0))
        }
    }.conflate()
}
