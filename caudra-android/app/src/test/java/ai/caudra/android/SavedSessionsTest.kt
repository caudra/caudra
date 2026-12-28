package ai.caudra.android

import ai.caudra.android.network.SAVED
import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class SavedSessionsTest {
    @Test fun savedRowsOpenTheirSessionButClaimNothingAboutItsActivity() {
        val session = Session("one", "self", "Trip", "Notes", "Draft", "waiting", 5, "Laptop", "/work/path", pinned = true, pinOrder = 3,
            canArrange = true, host = "node", blocker = "permission", mode = "build", waitingSince = 4, hasReply = true, unseen = true, space = "spc_a")
        val saved = requireNotNull(SavedSessions.decode(SavedSessions(42, listOf(session)).encode()))
        assertEquals(42L, saved.saved)
        val row = saved.rows.single()
        assertEquals(session.copy(status = SAVED, blocker = null, mode = null, waitingSince = null, unseen = false), row)
        assertEquals(Filter.Recent, row.group)
        val hub = Server("hub", "Desk")
        val waiting = HubState(active = hub, sessions = listOf(row.copy(status = "waiting", blocker = "permission")))
        assertNull(waiting.resolve(hub, "self", "one", "permission"))
        assertEquals("one", waiting.resolve(hub, "self", "one")?.id)
    }

    @Test fun keepOnlyTheMostRecentSessions() {
        val rows = List(200) { Session("$it", "self", "Chat $it", "", "", "working", it.toLong()) }
        val copy = requireNotNull(SavedSessions.decode(SavedSessions(42, rows).encode()))
        assertEquals(100, copy.rows.size)
        assertEquals("Chat 199", copy.rows.first().title)
        assertNull(SavedSessions.decode("{"))
    }
}
