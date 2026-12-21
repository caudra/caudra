package ai.caudra.android.notifications

import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SessionFollowsTest {
    private val computer = Server("work", "Desk")
    private val row = Session("s", "self", "Build", "", "", "idle", 0)
    private val registered = PushStatus(serverId = computer.id, registered = true, follows = setOf("terminal" to row.id))
    private val changes = mutableListOf<Triple<String, String, Boolean>>()
    private var setups = 0

    private fun actions(status: PushStatus) = SessionFollows(computer, status, { setups++ }) { node, id, follow ->
        changes += Triple(node, id, follow)
    }

    @Test fun onlyTheSameComputerHolderAndSessionCanUnfollow() {
        val terminal = row.copy(host = "terminal")
        assertNull(actions(registered.copy(serverId = "home")).action(terminal))
        val follows = actions(registered)
        assertFalse(requireNotNull(follows.action(row)).following)
        assertFalse(requireNotNull(follows.action(terminal.copy(id = "other"))).following)
        val held = requireNotNull(follows.action(terminal))
        assertTrue(held.following)
        held.click()
        requireNotNull(follows.action(row.copy(node = "linked"))).click()
        assertEquals(listOf(Triple("terminal", row.id, false), Triple("linked", row.id, true)), changes)
    }

    @Test fun setupDoesNotFollowAndPendingChangesCannotBeRepeated() {
        val off = PushStatus(serverId = computer.id)
        requireNotNull(actions(off).action(row)).click()
        assertEquals(1, setups)
        assertTrue(changes.isEmpty())
        assertFalse(requireNotNull(actions(registered.copy(loading = true)).action(row)).enabled)
        assertFalse(requireNotNull(actions(off.copy(loading = true)).action(row)).enabled)
    }
}
