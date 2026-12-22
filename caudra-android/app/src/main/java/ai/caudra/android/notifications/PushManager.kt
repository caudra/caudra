package ai.caudra.android.notifications

import ai.caudra.android.chat.pathSegment
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerError
import ai.caudra.android.network.vault
import ai.caudra.push.AlertStore
import ai.caudra.push.AnswerKeys
import ai.caudra.push.AppVisibility
import ai.caudra.push.CatchUpJob
import ai.caudra.push.ChannelKind
import ai.caudra.push.GOOGLE_CHANNEL_NAME
import ai.caudra.push.LiveCards
import ai.caudra.push.LiveStore
import ai.caudra.push.PLAY_SERVICES
import ai.caudra.push.PREFERENCES
import ai.caudra.push.PushEvents
import ai.caudra.push.PushNotifications
import ai.caudra.push.PushStore
import ai.caudra.push.SESSIONS_CHANNEL
import ai.caudra.push.catchUpAfter
import ai.caudra.push.parseMissed
import ai.caudra.push.pushChannels
import android.app.Application
import android.app.NotificationManager
import android.content.Context
import android.os.Build
import android.os.Bundle
import androidx.core.app.NotificationManagerCompat
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelChildren
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject
import org.unifiedpush.android.connector.UnifiedPush

private const val PUSH = "/api/devices/self/push"
private const val FOLLOWS = "/api/devices/self/follows"
private const val VAPID = "/api/push/vapid"
private const val REQUEST_MS = 15_000L
private const val ARRIVAL_MS = 60_000L
private const val REGISTRATION_WAIT_MS = 10_000L
private const val REGISTRATION_RETRIES = 3
private const val NOTE = "Caudra notifies you when a session needs you"
private const val CHOOSE_SERVICE = "Choose an installed push service."
private const val REGISTRATION_FAILED = "The push service couldn’t register this phone. Try again or choose another service."
private const val UNAVAILABLE = "This hub can’t send push notifications. Check caudra serve on the hub."
private val subscriptionFields = listOf("endpoint", "p256dh", "auth")

internal data class PushChannel(val id: String, val name: String, val google: Boolean, val saved: Boolean)

internal data class PushStatus(
    val serverId: String? = null,
    val offer: Boolean = false,
    val enabled: Boolean = false,
    val registered: Boolean = false,
    val loading: Boolean = false,
    val error: String? = null,
    val message: String? = null,
    val channels: List<PushChannel> = emptyList(),
    val follows: Set<Pair<String, String>> = emptySet(),
)

private class PushProblem(val detail: String) : Exception()

internal fun defaultChannel(channels: List<PushChannel>): PushChannel? =
    channels.firstOrNull { it.saved } ?: channels.singleOrNull()

internal fun Context.sessionsBlocked() = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
    getSystemService(NotificationManager::class.java).getNotificationChannel(SESSIONS_CHANNEL)?.importance == NotificationManager.IMPORTANCE_NONE

internal fun registrationFailure(reason: String?): String {
    if (reason == null || !reason.matches(Regex("GOOGLE:[A-Z0-9_]{1,64}"))) return REGISTRATION_FAILED
    return "Google Play services refused to register this phone (${reason.substringAfter(':')}). Try again or choose another service."
}

internal suspend fun awaitRegistration(request: suspend () -> Boolean): Boolean {
    for (attempt in 0..REGISTRATION_RETRIES) {
        withTimeoutOrNull(REGISTRATION_WAIT_MS shl attempt) { request() }?.let { return it }
    }
    return false
}

internal fun subscriptionBody(google: Boolean, field: (String) -> String?): JSONObject? {
    val body = JSONObject().put("kind", if (google) "fcm" else "unifiedpush").put("live", 1)
    for (name in subscriptionFields) {
        val value = field(name)
        if (value.isNullOrBlank()) return null
        body.put(name, value)
    }
    return body
}

internal fun followPath(node: String, session: String, generation: Long? = null): String {
    require(listOf(node, session).none { it.isBlank() || it == "." || it == ".." })
    val path = "$FOLLOWS/${pathSegment(node)}/${pathSegment(session)}"
    return if (generation == null) path else "$path?generation=$generation"
}

internal class PushManager(
    private val app: Application,
    scope: CoroutineScope,
    private val client: ServerClient,
    private val open: (instance: String, path: String) -> Unit,
) {
    private val store = PushStore(app)
    private val live = LiveStore(app)
    private val preferences = app.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)
    private val mutable = MutableStateFlow(PushStatus())
    val status = mutable.asStateFlow()
    private val jobs = SupervisorJob(scope.coroutineContext.job)
    private val work = CoroutineScope(scope.coroutineContext + jobs + Dispatchers.Main.immediate)
    private val serial = Mutex()
    private var selected: Server? = null
    private val probe = MutableStateFlow<String?>(null)
    private val registration = MutableStateFlow<Boolean?>(null)
    private var submitted: Bundle? = null
    private val events: (String, Bundle) -> Unit = { type, body ->
        scope.launch(Dispatchers.Main) { event(type, body) }
    }

    init {
        PushEvents.sink = events
        jobs.invokeOnCompletion {
            if (PushEvents.sink === events) {
                PushEvents.sink = null
                AppVisibility.visible = false
                AppVisibility.shown = null
            }
        }
        val paired = client.servers().map { it.id }.toSet()
        store.allowedInstances().filterNot(paired::contains).forEach(::clear)
        CatchUpJob.periodic(app)
    }

    fun select(server: Server?) {
        jobs.cancelChildren()
        submitted = null
        selected = server
        AppVisibility.shown = server?.id
        mutable.value = PushStatus(serverId = server?.id, enabled = server != null && store.allowed(server.id))
        sync()
    }

    fun foreground(visible: Boolean) {
        AppVisibility.visible = visible
        if (visible) {
            takeOpened()
            sync()
        } else {
            jobs.cancelChildren()
            mutable.value = status.value.copy(loading = false)
        }
    }

    fun takeOpened() {
        val tap = store.takeOpenedNotification() ?: return
        val id = tap.getString("instance") ?: return
        val path = tap.getString("path") ?: return
        if (client.servers().any { it.id == id }) open(id, path)
    }

    private fun event(type: String, body: Bundle) {
        if (type == "opened" && AppVisibility.visible) return takeOpened()
        if (type == "unregistered") collectRemovals()
        val server = selected ?: return
        if (server.id != body.getString("instance") || !AppVisibility.visible || !store.allowed(server.id)) return
        when (type) {
            "probe" -> probe.value = body.getString("probe")
            "followEnded", "unfollowed" -> {
                readFollows(server)
                if (type == "unfollowed") run(server) { flush() }
            }
            "registered" -> {
                val held = store.subscription(server.id) ?: return
                if (subscriptionFields.any { held.getString(it) != body.getString(it) }) return
                registration.value = true
                run(server, skip = { subscriptionFields.all { submitted?.getString(it) == body.getString(it) } }) { upload() }
            }
            "unregistered" -> if (store.subscription(server.id) == null) select(server)
            "failed" -> registration.value = false
        }
    }

    private fun channels(): List<PushChannel> {
        val manager = app.packageManager
        val play = runCatching { manager.getApplicationInfo(PLAY_SERVICES, 0).enabled }.getOrDefault(false)
        val saved = UnifiedPush.getSavedDistributor(app)
        return pushChannels(UnifiedPush.getDistributors(app), app.packageName, saved, play).map { channel ->
            val google = channel.kind == ChannelKind.GOOGLE
            val name = if (google) GOOGLE_CHANNEL_NAME else runCatching {
                manager.getApplicationLabel(manager.getApplicationInfo(channel.id, 0)).toString()
            }.getOrDefault(channel.id)
            PushChannel(channel.id, name, google, channel.saved)
        }
    }

    fun decline() {
        val server = selected ?: return
        if (!status.value.offer || store.hasChoice(server.id)) return
        store.allow(server.id, false)
        mutable.value = status.value.copy(offer = false)
    }

    fun enable(channelId: String) {
        val server = selected ?: return
        jobs.cancelChildren()
        run(server) {
            val choice = channels().find { it.id == channelId } ?: throw PushProblem(CHOOSE_SERVICE)
            if (!choice.saved) {
                for (instance in store.allowedInstances()) {
                    UnifiedPush.unregister(app, instance)
                    pendingDelete(instance, true)
                }
                store.clearSubscriptions()
                UnifiedPush.saveDistributor(app, choice.id)
            }
            store.allow(id, true)
            CatchUpJob.periodic(app)
            mutable.value = status.value.copy(offer = false, enabled = true, registered = false, channels = channels())
            synchronize()
        }
    }

    fun disable() {
        val server = selected ?: return
        jobs.cancelChildren()
        turnOff(server.id)
        mutable.value = PushStatus(serverId = server.id)
        sync()
    }

    private fun turnOff(id: String) {
        pendingDelete(id, true)
        clear(id)
    }

    private fun clear(id: String) {
        if (selected?.id == id) submitted = null
        store.allow(id, false)
        AnswerKeys.bind(app, id, null)
        runCatching { UnifiedPush.unregister(app, id) }
        store.clear(id)
        store.takeFailure(id)
        store.takeProbe(id)
        PushNotifications.forget(app, id)
        live.forget(id)
        CatchUpJob.periodic(app)
    }

    suspend fun unsubscribeBeforeForget(server: Server) {
        if (selected?.id == server.id) jobs.cancelChildren()
        if (!store.allowed(server.id) && !needsDelete(server.id)) return
        turnOff(server.id)
        try {
            server.call("DELETE", PUSH)
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            return
        }
    }

    fun forget(server: Server) {
        if (selected?.id == server.id) select(null)
        if (store.allowed(server.id)) clear(server.id)
        pendingDelete(server.id, false)
    }

    fun paired(server: Server) {
        if (selected?.id == server.id) jobs.cancelChildren()
        if (store.allowed(server.id)) {
            clear(server.id)
            store.allow(server.id, true)
            CatchUpJob.periodic(app)
        }
        pendingDelete(server.id, false)
        if (selected?.id == server.id) select(server)
    }

    private fun needsDelete(id: String) = preferences.getBoolean("delete.$id", false)

    private fun pendingDelete(id: String, pending: Boolean) {
        val edit = preferences.edit()
        if (pending) edit.putBoolean("delete.$id", true) else edit.remove("delete.$id")
        edit.apply()
    }

    private fun collectRemovals() {
        for (id in store.takeUnregistered()) {
            if (store.allowed(id) && store.subscription(id) == null) pendingDelete(id, true)
        }
    }

    fun sync() {
        val server = selected ?: return
        if (!AppVisibility.visible) return
        collectRemovals()
        val offer = !store.hasChoice(server.id) && (Build.VERSION.SDK_INT >= 33 || NotificationManagerCompat.from(app).areNotificationsEnabled())
        mutable.value = status.value.copy(offer = false, channels = runCatching { channels() }.getOrDefault(emptyList()))
        readFollows(server)
        if (status.value.loading) return
        if (store.allowed(server.id) || needsDelete(server.id)) run(server) { synchronize() }
        else if (offer) run(server) {
            publicKey()
            mutable.value = status.value.copy(offer = true)
        }
    }

    private suspend fun Server.publicKey(): String = (JSONObject(call("GET", VAPID)).opt("public_key") as? String)
        ?.takeIf { it.isNotBlank() } ?: throw PushProblem(UNAVAILABLE)

    private suspend fun Server.synchronize() {
        mutable.value = status.value.copy(registered = false)
        if (needsDelete(id)) {
            call("DELETE", PUSH)
            pendingDelete(id, false)
        }
        if (!store.allowed(id)) return
        if (!NotificationManagerCompat.from(app).areNotificationsEnabled()) {
            throw PushProblem("Allow Caudra notifications in Android settings.")
        }
        if (status.value.channels.none { it.saved }) throw PushProblem(CHOOSE_SERVICE)
        val key = publicKey()
        store.takeFailure(id)
        registration.value = null
        val ready = awaitRegistration {
            UnifiedPush.register(app, id, NOTE, key)
            store.subscription(id) != null || registration.first { it != null } == true
        }
        if (!ready) {
            if (registration.value == false) throw PushProblem(registrationFailure(store.takeFailure(id)))
            throw PushProblem("The push service didn’t answer. Check that it can run in the background, then try again.")
        }
        upload()
        flush()
        reconcile()
    }

    private suspend fun Server.upload() {
        val channel = status.value.channels.find { it.saved } ?: throw PushProblem(CHOOSE_SERVICE)
        val subscription = store.subscription(id) ?: throw PushProblem(REGISTRATION_FAILED)
        val body = subscriptionBody(channel.google, subscription::getString) ?: throw PushProblem(REGISTRATION_FAILED)
        call("PUT", PUSH, body)
        val held = JSONObject(call("GET", PUSH))
        if (held.has("endpoint") && held.opt("endpoint") != body.getString("endpoint")) {
            throw PushProblem("The hub didn’t save this phone’s subscription. Register again.")
        }
        submitted = subscription
        mutable.value = status.value.copy(registered = true)
        val binding = if (app.vault.enabled) null else withTimeoutOrNull(REQUEST_MS) { client.pushBinding(this@upload) }
        withContext(Dispatchers.IO) {
            synchronized(AnswerKeys) {
                ensureActive()
                AnswerKeys.bind(app, id, binding)
            }
        }
        val alerts = AlertStore(app)
        val generation = alerts.generation(id)
        val floor = alerts.ledger(id).floor
        val after = catchUpAfter(floor, PushNotifications.shown(app, id))
        val missed = try {
            parseMissed(call("GET", "$PUSH/missed" + (after?.let { "?after=$it" } ?: "")))
        } catch (e: ServerError) {
            if (e.status == 404 || e.status == 405) return
            throw e
        }
        if (floor == null) PushNotifications.seed(app, id, generation, missed.cursor)
        else PushNotifications.catchUp(app, id, generation, missed)
    }

    fun test() {
        val server = selected ?: return
        if (!status.value.registered) return
        run(server) {
            val token = UUID.randomUUID().toString()
            val result = JSONObject(call("POST", "$PUSH/test", JSONObject().put("probe", token)))
            when (result.getString("status")) {
                "accepted" -> mutable.value = status.value.copy(message = "Sent. Waiting up to a minute for this phone to receive the test…")
                "gone" -> {
                    mutable.value = status.value.copy(registered = false)
                    submitted = null
                    store.clear(id)
                    UnifiedPush.unregister(app, id)
                    throw PushProblem("This subscription expired. Register this phone again.")
                }
                else -> throw PushProblem("The push service didn’t accept the test. Try registering again.")
            }
            if (store.takeProbe(id) != token && withTimeoutOrNull(ARRIVAL_MS) { probe.first { it == token } } == null) {
                throw PushProblem("The push service accepted the test, but it hasn’t reached this phone.")
            }
            mutable.value = status.value.copy(message = "This phone received the test notification.")
        }
    }

    fun setFollowing(server: Server, node: String, session: String, follow: Boolean, report: (String) -> Unit) {
        if (status.value.loading) return
        run(server, onError = report) {
            val held = live.record(id, node, session)?.takeIf { it.following }
            if (!follow) {
                if (held != null) LiveCards.dismiss(app, id, node, session, held.generation)
                flush()
            } else if (held == null && status.value.registered && store.allowed(id)) {
                arm(node, session)
                if (live.record(id, node, session)?.following == true) {
                    report("Following this turn or the next one that starts within two minutes.")
                }
            }
        }
    }

    fun checkFollows(server: Server) {
        if (!status.value.loading && status.value.registered) run(server) { reconcile() }
    }

    suspend fun beforePrompt(server: Server, node: String, session: String) = withContext(Dispatchers.Main.immediate) {
        if (selected?.id != server.id || !status.value.registered || !live.followTurns) return@withContext
        val pending = run(server) { arm(node, session) }
        try {
            pending.await()
        } catch (_: CancellationException) {
            currentCoroutineContext().ensureActive()
        } finally {
            pending.cancel()
        }
    }

    private suspend fun Server.arm(node: String, session: String) {
        val path = followPath(node, session)
        val following = live.record(id, node, session)?.following == true
        LiveCards.arm(app, id, node, session, 0)
        try {
            val generation = JSONObject(call("PUT", path)).getLong("generation")
            LiveCards.arm(app, id, node, session, generation)
        } catch (e: Exception) {
            if (!following) LiveCards.disarm(app, id, node, session)
            if (e is ServerError && e.status == 404) throw PushProblem(
                if (node == "self") "Session not found. Refresh the session list and try again."
                else "To follow this session, it must be open on the linked node."
            )
            throw e
        }
    }

    private fun readFollows(server: Server) {
        val keys = live.follows(server.id).map { it.getString("node")!! to it.getString("session")!! }
        mutable.value = status.value.copy(follows = keys.toSet())
    }

    private suspend fun Server.flush() {
        for (item in live.pendingUnfollows().filter { it.instance == id }) {
            remove(item.node, item.session, item.generation)
            live.acknowledgeUnfollow(item)
        }
    }

    private suspend fun Server.remove(node: String, session: String, generation: Long) {
        try {
            call("DELETE", followPath(node, session, generation))
        } catch (e: ServerError) {
            if (e.status !in setOf(404, 409, 412)) throw e
        }
    }

    private suspend fun Server.reconcile() {
        val remote = try {
            JSONObject(call("GET", FOLLOWS)).getJSONArray("follows")
        } catch (e: ServerError) {
            if (e.status != 404) throw e
            null
        }
        readFollows(this)
        val local = status.value.follows.toMutableSet()
        if (remote != null) for (index in 0 until remote.length()) {
            val row = remote.getJSONObject(index)
            val node = row.getString("node")
            val session = row.getString("session")
            val generation = row.getLong("generation")
            if (local.remove(node to session)) LiveCards.arm(app, id, node, session, generation)
            else remove(node, session, generation)
        }
        for ((node, session) in local) LiveCards.disarm(app, id, node, session)
    }

    private suspend fun Server.call(method: String, path: String, body: JSONObject? = null): String {
        val result = withTimeoutOrNull(REQUEST_MS) { client.request(this@call, method, path, body) }
        currentCoroutineContext().ensureActive()
        return result ?: throw PushProblem("The server didn’t answer. Try again.")
    }

    private fun run(server: Server, skip: () -> Boolean = { false }, onError: ((String) -> Unit)? = null,
        action: suspend Server.() -> Unit) = work.async {
        serial.withLock {
            ensureActive()
            if (selected?.id != server.id || !AppVisibility.visible || skip()) return@withLock
            mutable.value = status.value.copy(loading = true, error = null, message = null)
            try {
                server.action()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                ensureActive()
                val detail = when {
                    e is PushProblem -> e.detail
                    e is ServerError && e.status == 409 && e.body.contains("not_registered") -> {
                        mutable.value = status.value.copy(registered = false)
                        "This phone isn’t registered on the hub. Choose a push service to register again."
                    }
                    e is ServerError && e.status == 409 && e.body.contains("too_many_follows") -> "You can follow eight sessions. Unfollow one to add another."
                    e is ServerError && e.status == 409 -> UNAVAILABLE
                    e is ServerError && e.status == 429 -> "Wait a moment before sending another test."
                    e is ServerError -> "The server returned HTTP ${e.status}."
                    else -> "Couldn’t update notifications. Check your connection and try again."
                }
                mutable.value = status.value.copy(error = detail, message = null)
                onError?.invoke(detail)
            } finally {
                if (selected?.id == server.id && status.value.loading) {
                    readFollows(server)
                    mutable.value = status.value.copy(loading = false)
                }
            }
        }
    }
}
