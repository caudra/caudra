package ai.caudra.android.chat

import org.json.JSONObject

internal data class History(val cursor: Int, val snapshot: String, val loading: Boolean = false, val failed: Boolean = false) {
    fun params(session: String): JSONObject = JSONObject()
        .put("sessionId", session).put("cursor", cursor).put("snapshotId", snapshot)

    fun page(result: JSONObject): Pair<Transcript, History?> {
        require(result.opt("snapshotChanged") == false && result.text("snapshotId") == snapshot)
        require(result.opt("end") == cursor && result.opt("total") as Int >= cursor)
        val start = result.opt("start") as Int
        require(start in 0 until cursor && result.has("prevCursor"))
        require(if (start == 0) result.isNull("prevCursor") else result.opt("prevCursor") == start)
        val updates = result.getJSONArray("updates")
        val earlier = Transcript("$cursor:")
        for (index in 0 until updates.length()) {
            val update = updates.getJSONObject(index)
            require(update.text("sessionUpdate") != null)
            earlier.apply(update)
            update.optJSONObject("_meta")?.optJSONObject("caudra")?.objects("notices")?.forEach(earlier::event)
        }
        return earlier to if (start == 0) null else History(start, snapshot)
    }

    companion object {
        fun partial(result: JSONObject): Boolean {
            val meta = result.optJSONObject("_meta")?.optJSONObject("caudra") ?: return false
            return "session/transcript" in meta.strings("features") && meta.optJSONObject("transcript")?.opt("start") != 0
        }

        fun fromLoad(result: JSONObject): History? {
            val meta = result.optJSONObject("_meta")?.optJSONObject("caudra") ?: return null
            if ("session/transcript" !in meta.strings("features")) return null
            val span = meta.optJSONObject("transcript") ?: return null
            val cursor = span.opt("prevCursor") as? Int ?: return null
            val snapshot = span.text("snapshotId")?.takeIf { it.isNotBlank() } ?: return null
            val total = span.opt("total") as? Int ?: return null
            if (cursor <= 0 || span.opt("start") != cursor || total < cursor || span.opt("end") != total) return null
            return History(cursor, snapshot)
        }
    }
}
