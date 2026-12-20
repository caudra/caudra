package ai.caudra.android

import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import android.content.Context
import android.util.AtomicFile
import java.io.File
import java.io.IOException
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

internal const val MAX_SESSIONS = 100
private const val MAX_TITLE = 256
private const val MAX_PREVIEW = 512

internal data class SavedSessions(val saved: Long, val rows: List<Session>) {
    fun encode(): String {
        val entries = JSONArray()
        for (row in rows.sortedByDescending { it.updated }.take(MAX_SESSIONS)) {
            entries.put(JSONObject().put("title", row.title.take(MAX_TITLE)).put("project", row.project.take(MAX_TITLE))
                .put("preview", row.preview.take(MAX_PREVIEW)).put("machine", row.machine.take(MAX_TITLE))
                .put("updated", row.updated))
        }
        return JSONObject().put("saved", saved).put("entries", entries).toString()
    }

    companion object {
        fun decode(text: String): SavedSessions? = try {
            val json = JSONObject(text)
            val entries = json.getJSONArray("entries")
            SavedSessions(json.getLong("saved"), List(entries.length().coerceAtMost(MAX_SESSIONS)) { index ->
                val row = entries.getJSONObject(index)
                Session(index.toString(), "cached", row.getString("title"), row.getString("project"),
                    row.getString("preview"), "idle", row.getLong("updated"), row.getString("machine"))
            })
        } catch (_: JSONException) {
            null
        }
    }
}

internal class SessionCache(context: Context) {
    private val directory = context.noBackupFilesDir
    private fun file(server: Server) = AtomicFile(File(directory, "recent-${server.id}.json"))

    @Synchronized fun remove(server: Server) = file(server).delete()

    @Synchronized fun read(server: Server): SavedSessions? = try {
        SavedSessions.decode(file(server).readFully().decodeToString())
    } catch (_: IOException) {
        null
    }

    @Synchronized fun write(server: Server, copy: SavedSessions) {
        val target = file(server)
        val bytes = copy.encode().encodeToByteArray()
        try {
            val stream = target.startWrite()
            try {
                stream.write(bytes)
                target.finishWrite(stream)
            } catch (_: IOException) {
                target.failWrite(stream)
            }
        } catch (_: IOException) {
            return
        }
    }
}
