package ai.caudra.android.computers

import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SessionBlocksTest {
    private fun item(id: String, content: Content, supersedes: String? = null, partial: Boolean = false) = SessionItem(id, supersedes, partial, content)
    private fun entry(index: Int) = SessionEntry(1, "s$index", "", "m", 0, 1, false)
    private fun user(id: String, text: String) = KeptBlock.Message(id, Speaker.User, text, false)
    private fun assistant(id: String, text: String) = KeptBlock.Message(id, Speaker.Assistant, text, false)

    @Test fun liveTextJoinsAndEachToolShowsOnce() {
        val blocks = liveBlocks(
            listOf(
                TurnEvent.Said("a"), TurnEvent.Said("b"), TurnEvent.ToolStarted("1", "shell"), TurnEvent.ToolStarted("2", "read"),
                TurnEvent.ToolFinished("1", "shell", true), TurnEvent.Said("c"), TurnEvent.ToolFinished("9", "lost", false), TurnEvent.Truncated,
            ),
        )
        assertEquals(
            listOf(
                LiveBlock.Text("ab"), LiveBlock.Tool("1", "shell", ToolState.Failed), LiveBlock.Tool("2", "read", ToolState.Running),
                LiveBlock.Text("c"), LiveBlock.Tool("9", "lost", ToolState.Done), LiveBlock.Note(EVENTS_CUT),
            ),
            blocks,
        )
    }

    @Test fun replacedItemsGoAndResultsJoinTheirCalls() {
        val blocks = keptBlocks(
            listOf(
                item("1", Content.User("q")), item("2", Content.Assistant("draft", false)), item("3", Content.Assistant("sum", true), supersedes = "2"),
                item("4", Content.ToolCall("c", "shell")), item("5", Content.ToolResult("c", "out", true), partial = true),
                item("6", Content.ToolResult("gone", "late", false)), item("7", Content.Unknown),
            ),
        )
        assertEquals(
            listOf(
                user("1", "q"), KeptBlock.Message("3", Speaker.Summary, "sum", false), KeptBlock.Tool("4", "shell", "out", true, true),
                KeptBlock.Tool("6", TOOL_CALL, "late", false, false),
            ),
            blocks,
        )
    }

    @Test fun aRunningTurnShowsOnceWhileTheCopyCatchesUp() {
        val turn = LiveTurn("s", "again", events = listOf(TurnEvent.Said("first "), TurnEvent.Said("second")))
        val before = listOf(user("1", "q"), assistant("2", "a"))
        val live = listOf(LiveBlock.Text("first second"))
        assertEquals(JoinedTurn(before, "again", live), joinTurn(before, turn, copied = false))
        val caught = before + user("3", "again")
        assertEquals(JoinedTurn(caught, null, live), joinTurn(caught + assistant("4", "first "), turn, copied = false))
        assertEquals(JoinedTurn(caught), joinTurn(caught, turn, copied = true))
        assertEquals(JoinedTurn(caught, null, live), joinTurn(caught, turn.copy(prompt = null), copied = false))
        assertEquals(JoinedTurn(before), joinTurn(before, null, copied = false))
    }

    @Test fun aSamePromptWithAnotherAnswerIsAnEarlierTurn() {
        val kept = listOf(user("1", "again"), assistant("2", "older answer"))
        val turn = LiveTurn("s", "again", events = listOf(TurnEvent.Said("new")))
        assertEquals(kept, joinTurn(kept, turn, copied = false).blocks)
        assertEquals("again", joinTurn(kept, turn, copied = false).prompt)
    }

    @Test fun onlyAWholeAndNewerCopyHoldsTheTurn() {
        val copy = Transcript(emptyList(), 4, incomplete = false, more = false)
        assertTrue(copy.holdsTurnSince(3) && copy.holdsTurnSince(null))
        assertFalse(copy.holdsTurnSince(4) || copy.copy(incomplete = true).holdsTurnSince(3) || copy.copy(more = true).holdsTurnSince(3))
    }

    private fun page(revision: Long, at: Long, next: Long?) = TranscriptPage(false, revision, listOf(item("$revision-$at", Content.User("$at"))), next)

    @Test fun aCopyThatChangesBetweenPagesIsReadFromTheStart() = runTest {
        val asked = mutableListOf<Long>()
        var revision = 1L
        val transcript = readTranscript(3) { after ->
            asked += after
            if (asked.size == 3) revision = 2
            page(revision, after, (after + 1).takeIf { it < 4 })
        }
        assertEquals(listOf(0L, 1L, 2L, 0L, 1L, 2L), asked)
        assertEquals(listOf("2-0", "2-1", "2-2"), transcript.items.map { it.id })
        assertTrue(transcript.more)
    }

    @Test fun aCopyThatKeepsChangingStillAnswers() = runTest {
        var revision = 0L
        val transcript = readTranscript(5) { after -> page(++revision, after, after + 1) }
        assertEquals(1, transcript.items.size)
        assertTrue(transcript.more)
        assertTrue(revision < 10)
    }

    @Test fun sessionsLookOnePageFurtherForOlderOnes() = runTest {
        val all = List(5, ::entry)
        val asked = mutableListOf<String?>()
        suspend fun pages(count: Int) = readSessions(count) { before ->
            asked += before
            SessionList(all.drop(all.indexOfFirst { it.session == before } + 1).take(2), if (before == null) listOf("s0") else emptyList())
        }
        assertEquals(SessionPages(all.take(2), listOf("s0"), true), pages(1))
        assertEquals(SessionPages(all.take(4), listOf("s0"), true), pages(2))
        assertEquals(SessionPages(all, listOf("s0"), false), pages(9))
        assertEquals(listOf(null, "s1"), asked.take(2))
    }
}
