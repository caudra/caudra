package ai.caudra.android.workspace

import ai.caudra.android.files.workbenchId
import ai.caudra.android.network.ServerError
import ai.caudra.android.network.Session
import android.content.SharedPreferences
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CancellationException
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

private const val LINK_TTL = 24 * 60 * 60 * 1000L

internal class QueueRoute(val place: Place) {
    var selected by mutableStateOf<Launch?>(null)
    var card by mutableStateOf<CardPanel?>(null)
    var lane by mutableStateOf<String?>(null)
}

internal class Launch(
    var shown: Handoff,
    val fresh: Boolean,
    val read: suspend (QueueItem) -> Handoff,
    val started: (String) -> Unit,
) {
    var draft by mutableStateOf(shown.text)
    var changed: Handoff? = null
    var session: String? = null
    var destination = shown.item.place.key
}

internal class Launches(
    private val api: QueueApi,
    private val storage: SharedPreferences,
    private val saved: () -> Unit,
) {
    private val started = mutableSetOf<String>()
    private val linking = mutableSetOf<String>()
    private var forgotten = false
    var route by mutableStateOf<QueueRoute?>(null)

    private fun key(item: QueueItem) = JSONArray(listOf(item.place.node, item.place.tree, item.card, item.key, item.connection, item.repo)).toString()

    fun launched(item: QueueItem) = key(item) in started

    suspend fun open(item: QueueItem, fresh: Boolean): Launch {
        val source = api.read(item)
        check(!forgotten && !launched(item))
        return Launch(source, fresh, api::read) { id ->
            if (!forgotten && started.add(key(item)) && item.card) {
                val link = JSONObject().put("node", item.place.node).put("tree", item.place.workbenchId())
                    .put("card", item.key).put("session", id).put("at", System.currentTimeMillis())
                storage.edit().putString("${item.place.node}/$id", link.toString()).apply()
                saved()
            }
        }
    }

    suspend fun linkSaved(sessions: List<Session>): Boolean {
        var refused = false
        for ((key, raw) in storage.all) {
            if (forgotten || !linking.add(key)) continue
            try {
                val record = JSONObject(raw as? String ?: "")
                val node = record.getString("node")
                val session = record.getString("session")
                if (System.currentTimeMillis() - record.getLong("at") < LINK_TTL) {
                    if (sessions.none { it.node == node && it.id == session }) continue
                    api.link(node, record.getString("tree"), record.getString("card"), session)
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (error: Exception) {
                if (error !is JSONException && (error !is ServerError || error.status >= 500)) continue
                refused = true
            } finally {
                linking.remove(key)
            }
            if (!forgotten) storage.edit().remove(key).apply()
        }
        return !refused
    }

    fun forget() {
        forgotten = true
        route = null
        started.clear()
        storage.edit().clear().apply()
    }
}
