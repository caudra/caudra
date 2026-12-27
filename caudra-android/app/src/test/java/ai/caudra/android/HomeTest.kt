package ai.caudra.android

import ai.caudra.android.chat.nextWaiting
import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import ai.caudra.android.network.SessionStates
import ai.caudra.android.spaces.parseSpaces
import ai.caudra.android.spaces.spaceFixtures
import java.io.File
import org.json.JSONArray
import org.json.JSONObject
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

    @Test fun decisionsOutrankPlansAndFailuresRegardlessOfNewActivity() {
        val first = waiting.copy(blocker = "question", waitingSince = 1L)
        val second = waiting.copy(id = "3", blocker = "permission", waitingSince = 2L, updated = 100L)
        val plan = waiting.copy(id = "4", blocker = "plan", waitingSince = 0L)
        val provider = waiting.copy(id = "6", blocker = "provider", waitingSince = 0L)
        val failed = last.copy(id = "5", status = "failed", pinned = true)
        val rows = listOf(provider, plan, failed, second, first, last)
        val result = highlights(rows, failed.key)
        assertEquals(first, result.lead)
        assertEquals(listOf(second, plan, provider, failed), result.sections[Filter.Waiting])
        assertEquals(second, nextWaiting(rows, first.key))
        assertEquals(first, otherSessions(rows, last.key, "").first())
        assertEquals(Filter.Waiting, openingFilter(listOf(failed)))
    }

    @Test fun aSessionNamesItsSpace() {
        val spaces = parseSpaces(File(spaceFixtures, "spaces.json").readText())
        val statuses = JSONObject(File(spaceFixtures, "events.json").readText()).getJSONArray("snapshot")
        val states = SessionStates().apply { accept("snapshot", statuses.toString()) }
        val row = last.copy(project = "app", machine = "Studio", node = "other")
        val open = states.applyTo(List(statuses.length()) { last.copy(id = statuses.getJSONObject(it).getString("session"), project = "app") })
        assertEquals(listOf("app", "Caudra · app", "app"), open.map { it.contextLabel(spaces) })
        assertEquals(listOf("app", "app", "app"), open.map { it.contextLabel(null) })
        val labels = spaces.spaces.associate { it.name to row.copy(space = it.id).contextLabel(spaces) }
        assertEquals("Release · app · Studio", labels["Release"])
        assertEquals("app · Studio", labels["General"])
        assertEquals("app · Studio", row.copy(space = "spc_elsewhere").contextLabel(spaces))
    }

    @Test fun nativeFocusAgreesWithTheSharedVectorsAndFitsNarrowWindows() {
        val vectors = JSONObject(File("../../caudra-serve/web/client/src/chat/todos/focus-vectors.json").readText())
        val cases = vectors.getJSONArray("cases")
        repeat(cases.length()) { index ->
            val case = cases.getJSONObject(index)
            val statuses = case.getJSONArray("statuses")
            val items = JSONArray()
            repeat(statuses.length()) { items.put(JSONObject().put("status", statuses.getString(it)).put("content", "Repeat")) }
            val progress = requireNotNull(TodoProgress.fromList(items))
            val focus = if (case.isNull("focus")) null else case.getInt("focus")
            assertEquals(case.getString("name"), focus, progress.focus)
            assertEquals(statuses.length(), progress.total)
            if (focus != null) for (slots in 3..12) {
                val shown = progress.window(slots)
                check(focus in shown)
                val hidden = listOf(shown.first > 0, shown.last < progress.total - 1).count { it }
                check(shown.count() + hidden <= slots)
            }
        }
    }

    @Test fun partialSummaryUsesGlobalPositionsAndNeverExpandsToAnUntrustedTotal() {
        val summary = JSONObject("""{"first":5,"total":2000000000,"done":4,"cancelled":1,"focus":6,
            "items":[{"text":"Run","status":"pending"},{"text":"Run","status":"in_progress"}]}""")
        val progress = requireNotNull(TodoProgress.fromSummary(summary))
        assertEquals(6, progress.focus)
        assertEquals(1..1, progress.window(3))
        assertEquals(2, progress.items.size)
        assertNull(TodoProgress.fromSummary(summary.put("focus", 1)))
        assertNull(TodoProgress.fromSummary(summary.put("focus", 6).put("first", Int.MAX_VALUE)))
        assertNull(TodoProgress.fromSummary(summary.put("first", 5).put("total", 6)))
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
