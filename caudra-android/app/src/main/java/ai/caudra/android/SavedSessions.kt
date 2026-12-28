package ai.caudra.android

import ai.caudra.android.chat.ReadPositions
import ai.caudra.android.chat.StartChoices
import ai.caudra.android.network.SAVED
import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import android.content.Context
import android.util.AtomicFile
import androidx.core.content.edit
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
            entries.put(JSONObject().put("id", row.id).put("node", row.node).putOpt("host", row.host).put("cwd", row.cwd)
                .put("title", row.title.take(MAX_TITLE)).put("project", row.project.take(MAX_TITLE))
                .put("preview", row.preview.take(MAX_PREVIEW)).put("machine", row.machine.take(MAX_TITLE))
                .put("updated", row.updated).put("replied", row.hasReply).put("pinned", row.pinned).putOpt("order", row.pinOrder)
                .put("arrange", row.canArrange).putOpt("space", row.space))
        }
        return JSONObject().put("saved", saved).put("entries", entries).toString()
    }

    companion object {
        fun decode(text: String): SavedSessions? = try {
            val json = JSONObject(text)
            val entries = json.getJSONArray("entries")
            SavedSessions(json.getLong("saved"), List(entries.length().coerceAtMost(MAX_SESSIONS)) { index ->
                val row = entries.getJSONObject(index)
                Session(row.getString("id"), row.getString("node"), row.getString("title"), row.getString("project"),
                    row.getString("preview"), SAVED, row.getLong("updated"), row.getString("machine"), row.getString("cwd"),
                    row.getBoolean("pinned"), (row.opt("order") as? Number)?.toLong(), row.getBoolean("arrange"), row.opt("host") as? String,
                    hasReply = row.getBoolean("replied"), space = row.opt("space") as? String)
            })
        } catch (_: JSONException) {
            null
        }
    }
}

internal class SessionCache(private val context: Context) {
    private val directory = context.noBackupFilesDir
    private val privacy = context.getSharedPreferences("offline-previews", Context.MODE_PRIVATE)
    private fun file(server: Server) = AtomicFile(File(directory, "recent-${server.id}.json"))

    fun enabled(server: Server) = privacy.getBoolean(server.id, true)

    fun setEnabled(server: Server, enabled: Boolean) {
        privacy.edit { putBoolean(server.id, enabled) }
    }

    @Synchronized fun clearDisabled(server: Server) {
        if (!enabled(server)) file(server).delete()
    }

    @Synchronized fun remove(server: Server) {
        privacy.edit { remove(server.id) }
        ReadPositions(context, server).forget()
        StartChoices.forget(context, server)
        file(server).delete()
    }

    @Synchronized fun read(server: Server): SavedSessions? = try {
        if (enabled(server)) SavedSessions.decode(file(server).readFully().decodeToString()) else null
    } catch (_: IOException) {
        null
    }

    @Synchronized fun write(server: Server, copy: SavedSessions) {
        if (!enabled(server)) return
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
