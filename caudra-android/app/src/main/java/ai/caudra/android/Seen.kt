package ai.caudra.android

import ai.caudra.android.chat.pathSegment
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.Session
import java.io.IOException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONException
import org.json.JSONObject

private const val SEEN_PATH = "/api/devices/self/seen"

private data class Look(val at: Long, val through: Long = at)

internal class Seen private constructor(private val since: Long, private val views: Map<Pair<String, String>, Look>) {
    fun isNew(row: Session) = (row.status == "idle" || row.status == "finished") && row.hasReply && row.blocker == null &&
        row.updated > maxOf(since, views[row.node to row.id]?.through ?: 0L)

    fun acknowledge(row: Session, at: Long): Seen {
        if (!isNew(row) || at < row.updated) return this
        return Seen(since, views + ((row.node to row.id) to Look(at, row.updated)))
    }

    companion object {
        fun parse(data: JSONObject, previous: Seen? = null): Seen {
            val since = data.getLong("since")
            require(since > 0)
            val rows = data.getJSONArray("seen")
            val views = buildMap<Pair<String, String>, Look> {
                repeat(rows.length()) { index ->
                    val row = rows.getJSONObject(index)
                    val key = row.getString("node") to row.getString("session")
                    val at = row.getLong("at")
                    if (at > (get(key)?.at ?: 0L)) {
                        val local = previous?.views?.get(key)?.takeIf { previous.since == since && it.at == at }
                        put(key, local ?: Look(at))
                    }
                }
            }
            return Seen(since, views)
        }
    }
}

internal suspend fun ServerClient.readSeen(server: Server, previous: Seen?) = withContext(Dispatchers.IO) {
    try {
        Seen.parse(JSONObject(request(server, "GET", SEEN_PATH)), previous)
    } catch (_: IllegalArgumentException) {
        null
    } catch (_: IOException) {
        null
    } catch (_: JSONException) {
        null
    }
}

internal suspend fun ServerClient.markSeen(server: Server, row: Session): Long? {
    if (row.id.isBlank() || row.id.all { it == '.' }) return null
    val path = "$SEEN_PATH/${pathSegment(row.node)}/${pathSegment(row.id)}"
    return try {
        JSONObject(request(server, "PUT", path)).getLong("at")
    } catch (_: IOException) {
        null
    } catch (_: JSONException) {
        null
    }
}
