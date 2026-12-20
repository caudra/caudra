package ai.caudra.android

import ai.caudra.android.chat.nextWaiting
import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class HomeTest {
    private val last = Session("1", "self", "A", "", "", "idle", 3L)
    private val other = last.copy(node = "other", updated = 4L)
    private val waiting = last.copy(id = "2", status = "waiting", updated = 1L)

    @Test fun launcherShowsThreeDistinctRecentChatsWithoutPreviews() {
        val latest = waiting.copy(id = "3", title = "  Fix\nthe\tbuild", preview = "private", updated = 5L)
        val state = HubState(active = Server("desk", "Desk"), sessions = listOf(waiting, last, other, latest, latest))
        val shortcuts = state.recentShortcuts()
        assertEquals(listOf("Fix the build", "2. A", "3. A"), shortcuts.map { it.label })
        assertEquals(listOf(latest, other, last), shortcuts.map { state.shortcutSession(it.id) })
        assertEquals(emptyList<ChatShortcut>(), state.copy(active = null).recentShortcuts())
    }

    @Test fun launcherBoundsTitlesAndSkipsInvalidSessionKeys() {
        val unsafe = last.copy(id = "a/b", updated = 6L)
        val split = last.copy(title = "a".repeat(47) + "\uD834\uDD1E")
        val state = HubState(active = Server("desk", "Desk"), sessions = listOf(unsafe, split))
        assertEquals("a".repeat(47), state.recentShortcuts().single().label)
        assertNull(state.shortcutSession("desk/self/a/b"))
    }

    @Test fun oldShortcutCannotOpenTheSameSessionOnAnotherServerOrNode() {
        val state = HubState(active = Server("one", "Desk"), sessions = listOf(last))
        val id = state.recentShortcuts().single().id
        assertNull(state.copy(active = Server("two", "Desk")).shortcutSession(id))
        assertNull(state.copy(sessions = listOf(other)).shortcutSession(id))
        assertNull(state.copy(sessions = null).shortcutSession(id))
        val moved = last.copy(host = "holder", title = "Renamed")
        assertEquals(moved, state.copy(sessions = listOf(moved)).shortcutSession(id))
    }

    @Test fun matchingComputerNamesStayDistinctAfterRepairingInAnotherOrder() {
        val first = Server("abcdef123", "Desk")
        val second = Server("abcdef234", "Desk")
        assertEquals("Desk", first.label(listOf(first)))
        assertEquals("Desk · abcdef1", first.label(listOf(second, first)))
        assertEquals("Desk · abcdef2", second.label(listOf(first, second)))
    }

    @Test fun decisionComesFirstAndOtherMachinesStayDistinct() {
        val result = highlights(listOf(last, other, waiting, last), last.key)
        assertEquals(waiting, result.lead)
        assertEquals(mapOf(Filter.Recent to listOf(other, last)), result.sections)
    }

    @Test fun switchingSkipsOnlyTheCurrentMachineAndSearchesAcrossSessions() {
        val remote = other.copy(machine = "Studio", preview = "Build passed")
        val pinned = last.copy(id = "3", pinned = true)
        val rows = listOf(remote, last, pinned, waiting, remote)
        assertEquals(listOf(waiting, pinned, remote), otherSessions(rows, last.key, ""))
        assertEquals(listOf(remote), otherSessions(rows, last.key, " studio "))
        assertEquals(listOf(remote), otherSessions(rows, last.key, "PASSED"))
    }

    @Test fun resumeOnlyOnTheRightMachine() {
        assertEquals(last, highlights(listOf(other, last), last.key).lead)
        assertEquals(other, highlights(listOf(other, last), "gone").lead)
        assertNull(highlights(emptyList(), last.key).lead)
    }

    @Test fun nextRequestSkipsTheCurrentChatButNotAnotherMachine() {
        val linked = waiting.copy(node = "other")
        assertEquals(linked, nextWaiting(listOf(last, waiting, linked), waiting.key))
        assertNull(nextWaiting(listOf(last, waiting), waiting.key))
    }
}
