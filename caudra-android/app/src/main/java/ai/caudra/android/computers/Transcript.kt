package ai.caudra.android.computers

private const val MAX_RESTARTS = 3

/** The hub's copy of a session as far as it was read. `more` tells that later messages follow. */
internal data class Transcript(val items: List<SessionItem>, val revision: Long, val incomplete: Boolean, val more: Boolean) {
    val blocks = keptBlocks(items)

    /** Whether it holds the whole of a turn that ended, which began when the copy was at revision `began`. */
    fun holdsTurnSince(began: Long?) = !incomplete && !more && revision != began
}

/** The first `pages` pages of a copy. One that changed between two pages is read from the start, and one that keeps
 * changing answers its first page only. */
internal suspend fun readTranscript(pages: Int, read: suspend (after: Long) -> TranscriptPage): Transcript {
    var restarts = 0
    while (true) {
        val first = read(0)
        var last = first
        val items = first.items.toMutableList()
        var count = 1
        while (count < pages && restarts < MAX_RESTARTS) {
            val page = read(last.next ?: break)
            if (page.revision != first.revision) break
            items += page.items
            last = page
            count++
        }
        val changed = count < pages && last.next != null
        if (!changed || restarts++ >= MAX_RESTARTS) return Transcript(items, first.revision, last.incomplete, last.next != null)
    }
}

/** The newest sessions of a computer, `more` when older ones follow. */
internal data class SessionPages(val sessions: List<SessionEntry>, val answering: List<String>, val more: Boolean)

/** The first `pages` pages. It looks one page further, as only that tells whether older sessions exist. */
internal suspend fun readSessions(pages: Int, read: suspend (before: String?) -> SessionList): SessionPages {
    val first = read(null)
    val sessions = first.sessions.toMutableList()
    var last = first.sessions
    var count = 1
    while (last.isNotEmpty()) {
        last = read(sessions.last().session).sessions
        if (count++ == pages) break
        sessions += last
    }
    return SessionPages(sessions.distinctBy { it.enrollment to it.session }, first.answering, last.isNotEmpty())
}
