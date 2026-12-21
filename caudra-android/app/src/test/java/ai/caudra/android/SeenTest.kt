package ai.caudra.android

import ai.caudra.android.chat.ChatState
import ai.caudra.android.chat.Message
import ai.caudra.android.chat.Phase
import ai.caudra.android.chat.Role
import ai.caudra.android.chat.readingStart
import ai.caudra.android.chat.resultKey
import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SeenTest {
    private val row = Session("s", "self", "Report", "", "All clear", "finished", 120, hasReply = true)
    private val server = Server("one", "Office")
    private fun views(at: Long, previous: Seen? = null) = Seen.parse(JSONObject("""{"since":100,"seen":[
        {"node":"self","session":"s","at":$at},{"node":"self","session":"s","at":99}
    ]}"""), previous)

    @Test fun signInAndLatestReadApplyOnlyToCompletedAnswersOnTheRightMachine() {
        val seen = views(120)
        assertFalse(seen.isNew(row))
        assertTrue(seen.isNew(row.copy(node = "other")))
        assertFalse(seen.isNew(row.copy(id = "other", updated = 100)))
        val next = row.copy(updated = 121, status = "idle")
        assertTrue(seen.isNew(next))
        assertFalse(seen.isNew(next.copy(hasReply = false)))
        for (status in listOf("working", "failed", "waiting", "unavailable")) assertFalse(seen.isNew(next.copy(status = status)))
    }

    @Test fun aLateWriteAndItsRefreshCannotCoverANewerResult() {
        val ack = views(105).acknowledge(row, 130)
        val next = row.copy(updated = 125)
        assertFalse(ack.isNew(row))
        assertTrue(ack.isNew(next))
        assertTrue(views(130, ack).isNew(next))
        assertFalse(views(140, ack).isNew(next))
    }

    @Test fun onlyTheCurrentHolderAndLiveBlockerCanOpenAnApproval() {
        val waiting = row.copy(status = "waiting", blocker = "question", host = "terminal")
        val state = HubState(active = server, live = true, sessions = listOf(waiting, waiting.copy(node = "remote", host = null)))
        fun HubState.find(node: String = "terminal") = resolve(server, node, row.id, "question")
        assertEquals(waiting, state.find())
        assertEquals(waiting, state.find("self"))
        assertNull(state.find("missing"))
        assertNull(state.copy(active = server.copy(id = "two")).find())
        assertNull(state.copy(offline = true).find())
        assertNull(state.copy(live = false).find())
        assertNull(state.copy(sessions = listOf(waiting.copy(host = "moved"))).find())
        assertNull(state.copy(sessions = listOf(waiting, waiting.copy(node = "terminal"))).find())
        assertNull(state.copy(sessions = listOf(row)).find("self"))
        assertNull(state.resolve(server, "self", row.id, "permission"))
    }

    @Test fun unreadStartUsesTheLastViewedReplyOrFallsBackToTheLatestTurn() {
        val shown = row.copy(unseen = true)
        val entries = listOf(Message("agent:old", Role.Agent, "Done"), Message("user:one", Role.User, "Check"),
            Message("agent:one", Role.Agent, "Looks good"), Message("user:two", Role.User, "Verify"),
            Message("thought:two", Role.Thought, "Running"), Message("agent:two", Role.Agent, row.preview))
        val state = ChatState(Phase.Ready, row.id, entries = entries)
        assertEquals("user:one", state.readingStart(shown, "agent:old")?.key)
        assertEquals("thought:two", state.readingStart(shown, "agent:missing")?.key)
        assertEquals("agent:two", state.copy(entries = entries.takeLast(1)).readingStart(shown, null)?.key)
        assertNull(state.readingStart(shown, "agent:two"))
        assertNull(state.readingStart(row, null))
        assertNull(state.readingStart(shown.copy(preview = "Stale"), null))
    }

    @Test fun matchOnlyTheLatestLoadedAnswerAndNotAnEarlierTurnOrPrompt() {
        val shown = row.copy(unseen = true)
        val answer = Message("reply", Role.Agent, "\n##> All    clear\nMore")
        val state = ChatState(Phase.Ready, row.id, entries = listOf(answer))
        assertEquals(answer.key, state.resultKey(shown))
        assertNull(state.copy(entries = listOf(answer, Message("next", Role.User, row.preview))).resultKey(shown))
        assertNull(state.copy(running = true).resultKey(shown))
        assertNull(state.copy(phase = Phase.Connecting).resultKey(shown))
        assertNull(state.resultKey(shown.copy(id = "another")))
        assertNull(state.resultKey(shown.copy(preview = "New answer")))
        assertNull(state.resultKey(shown.copy(hasReply = false)))
        val long = "𐐀".repeat(280)
        assertEquals(answer.key, state.copy(entries = listOf(answer.copy(text = long + "more"))).resultKey(shown.copy(preview = long)))
    }
}
