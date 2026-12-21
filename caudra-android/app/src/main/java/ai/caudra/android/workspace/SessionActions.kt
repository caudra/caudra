package ai.caudra.android.workspace

import ai.caudra.android.chat.nodePrefix
import ai.caudra.android.chat.pathSegment
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.Session
import ai.caudra.android.network.json
import java.io.IOException
import org.json.JSONObject

private const val UNCONFIRMED = "The server did not confirm the session change."

private fun JSONObject.integerOrNull(field: String): Long? = when (val value = opt(field)) {
    is Int -> value.toLong()
    is Long -> value
    else -> if (value === JSONObject.NULL) null else throw IOException(UNCONFIRMED)
}

internal class SessionActions(private val patch: suspend (String, JSONObject) -> String) {
    constructor(client: ServerClient, server: Server) : this({ path, body -> client.request(server, "PATCH", path, body) })

    suspend fun pin(session: Session, pinned: Boolean) {
        val body = JSONObject().put("pinned", pinned)
        if (pinned && session.pinOrder != null) body.put("pinOrder", session.pinOrder)
        change(session, body)
    }

    suspend fun archive(session: Session, archived: Boolean) {
        change(session, JSONObject().put("archived", archived))
    }

    private suspend fun change(session: Session, body: JSONObject) {
        if (listOf(session.node, session.id).any { it.isBlank() || it == "." || it == ".." }) throw IOException(UNCONFIRMED)
        val path = "${nodePrefix(session.node)}/sessions/${pathSegment(session.id)}"
        val reply = json(patch(path, body))
        val order = reply.integerOrNull("pinOrder")
        val archivedAt = reply.integerOrNull("archivedAt")
        val pinned = order != null
        if (reply.opt("id") != session.id || reply.opt("pinned") != pinned) throw IOException(UNCONFIRMED)
        if (archivedAt != null && archivedAt < 0) throw IOException(UNCONFIRMED)
        if (body.has("pinned") && body.opt("pinned") != pinned) throw IOException(UNCONFIRMED)
        if (body.has("pinOrder") && body.optLong("pinOrder") != order) throw IOException(UNCONFIRMED)
        if (body.has("archived") && body.opt("archived") != (archivedAt != null)) throw IOException(UNCONFIRMED)
    }
}
