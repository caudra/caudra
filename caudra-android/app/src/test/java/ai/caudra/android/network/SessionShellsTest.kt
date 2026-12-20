package ai.caudra.android.network

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

private const val REMOTE = "node_0aaaaaaaaaaaaaaaaaaaaaaaaa"
private const val OTHER = "node_0bbbbbbbbbbbbbbbbbbbbbbbbb"
private const val LISTED = """"running_shells":[{"call_id":"c1"},{"call_id":"c2","subagent":"t1","task":"job"},{"call_id":""},{"task":"lost"}]"""

class SessionShellsTest {
    private val row = Session("a", "self", "Title", "", "", "idle", 0)
    private val remote = row.copy(node = REMOTE)
    private val told = SessionShells(3, listOf(SessionShell("c1", null, null), SessionShell("c2", "t1", "job")))

    private fun status(fields: String, holder: String = REMOTE) = """{"session":"a","node":"$REMOTE","held_by":{"node":"$holder"},"state":"working"$fields}"""

    private fun SessionStates.shells() = applyTo(listOf(row, remote)).map { it.shells }

    @Test fun runningShellsBelongToTheExactNodeThatToldThem() {
        val states = SessionStates()
        states.accept("snapshot", "[${status(""","shells":3,$LISTED""")}]")
        assertEquals(listOf(null, told), states.shells())
        states.accept("status", status(""","shells":1,"running_shells":[{"call_id":"c1"},{"call_id":"c2"}]"""))
        assertEquals(SessionShells(2, listOf(SessionShell("c1", null, null), SessionShell("c2", null, null))), states.shells()[1])
        states.accept("status", status(""","shells":0,$LISTED"""))
        assertEquals(listOf(null, SessionShells(0, emptyList())), states.shells())
    }

    @Test fun shellsClearWhenTheHolderStopsSayingOrBecomesUnavailable() {
        val states = SessionStates()
        states.accept("snapshot", "[${status(""","shells":3,$LISTED""")}]")
        states.accept("status", status(""))
        assertEquals(listOf(null, null), states.shells())
        for (unavailable in listOf(status(""","offline":true,"shells":3,$LISTED"""), status(""","shells":3,$LISTED""", OTHER))) {
            states.accept("status", status(""","shells":3,$LISTED"""))
            assertEquals(told, states.shells()[1])
            states.accept("status", unavailable)
            assertEquals(listOf(null, null), states.shells())
        }
        assertNull(remote.copy(shells = told).unavailable().shells)
    }
}
