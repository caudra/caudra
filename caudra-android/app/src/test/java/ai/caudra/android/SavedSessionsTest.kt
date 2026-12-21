package ai.caudra.android

import ai.caudra.android.network.Session
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Test

class SavedSessionsTest {
    @Test fun staleCopiesCannotIdentifyOrApproveLiveRequests() {
        val session = Session("sensitive-id", "self", "Trip", "Notes", "Draft", "waiting", 5, "Laptop", "/private/path")
        val text = SavedSessions(42, listOf(session)).encode()
        assertFalse(text.contains(session.id))
        assertFalse(text.contains(session.cwd))
        val saved = requireNotNull(SavedSessions.decode(text))
        assertEquals(42L, saved.saved)
        assertEquals(session.copy(id = "0", node = "cached", status = "idle", cwd = ""), saved.rows.single())
    }

    @Test fun keepOnlyTheMostRecentSessions() {
        val rows = List(200) { Session("$it", "self", "Chat $it", "", "", "working", it.toLong()) }
        val copy = requireNotNull(SavedSessions.decode(SavedSessions(42, rows).encode()))
        assertEquals(100, copy.rows.size)
        assertEquals("Chat 199", copy.rows.first().title)
        assertNull(SavedSessions.decode("{"))
    }
}
