package ai.caudra.android.computers

import ai.caudra.android.network.ServerError
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.currentTime
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class TurnFollowerTest {
    private val finished = TurnStatus.Ended(TurnEnd.Finished)
    private val asked = mutableListOf<Triple<String, Long, Long>>()
    private val ended = mutableListOf<String>()
    private val answers = ArrayDeque<suspend () -> TurnView>()
    private val follower = TurnFollower({ session, seen, after ->
        asked += Triple(session, seen, after)
        answers.removeFirstOrNull()?.invoke() ?: awaitCancellation()
    }, ended = ended::add)

    private fun view(revision: Long, text: String, next: Long, status: TurnStatus = TurnStatus.Running, session: String = "s") =
        TurnView(session, status, listOf(TurnEvent.Said(text)), next, revision, emptyList())

    private fun text() = follower.turn!!.events.filterIsInstance<TurnEvent.Said>().joinToString("") { it.text }

    @Test fun eventsPageByWhatTheHubCountsUntilTheTurnEnds() = runTest {
        answers += { view(5, "b", 7) }
        answers += { view(6, "c", 9, finished) }
        follower.follow(view(2, "a", 4), "prompt")
        backgroundScope.launch { follower.run() }
        runCurrent()
        assertEquals(listOf(Triple("s", 2L, 4L), Triple("s", 5L, 7L)), asked)
        assertEquals("abc", text())
        assertEquals("prompt", follower.turn?.prompt)
        assertEquals(listOf("s"), ended)
    }

    @Test fun aLowerRevisionIsAnotherTurnReadFromItsStart() = runTest {
        answers += { view(3, "tail", 2, finished) }
        answers += { view(3, "whole new answer", 2, finished) }
        follower.follow(view(8, "old", 6), "prompt")
        backgroundScope.launch { follower.run() }
        runCurrent()
        assertEquals(listOf(Triple("s", 8L, 6L), Triple("s", 0L, 0L)), asked)
        assertEquals(listOf("prompt"), follower.past.map { it.prompt })
        assertNull(follower.turn?.prompt)
        assertEquals("whole new answer", text())
    }

    @Test fun aLostConnectionIsRetriedFromWhatShows() = runTest {
        answers += { throw IOException("gone") }
        answers += { view(3, "b", 2, finished) }
        follower.follow(view(1, "a", 1), "prompt")
        backgroundScope.launch { follower.run() }
        runCurrent()
        assertEquals("gone", follower.lost?.message)
        assertEquals(1, asked.size)
        advanceTimeBy(3_000)
        runCurrent()
        assertEquals(3_000, currentTime)
        assertEquals(asked[0], asked[1])
        assertNull(follower.lost)
        assertEquals("ab", text())
    }

    @Test fun aTurnTheHubForgotIsInterrupted() = runTest {
        answers += { throw ServerError(404, """{"error":"no turn","reason":"missing"}""") }
        follower.follow(view(1, "a", 1), "prompt")
        backgroundScope.launch { follower.run() }
        runCurrent()
        advanceTimeBy(60_000)
        assertEquals(1, asked.size)
        assertEquals(TurnStatus.Interrupted, follower.turn?.status)
        assertEquals("a", text())
    }

    @Test fun leavingStopsAndComingBackGoesOn() = runTest {
        follower.follow(view(1, "a", 1), "prompt")
        val watching = backgroundScope.launch { follower.run() }
        runCurrent()
        watching.cancel()
        runCurrent()
        assertTrue(follower.turn!!.running)
        assertNull(follower.lost)
        answers += { view(2, "b", 2, finished) }
        backgroundScope.launch { follower.run() }
        runCurrent()
        assertEquals("ab", text())
        assertFalse(follower.turn!!.running)
    }

    @Test fun anAnswerForAnEarlierTurnNeverReachesTheNext() = runTest {
        val late = CompletableDeferred<TurnView>()
        answers += { late.await() }
        follower.attach("one")
        backgroundScope.launch { follower.run() }
        runCurrent()
        late.complete(view(4, "one", 1, finished, "one"))
        follower.attach("two")
        runCurrent()
        assertEquals("two", follower.turn?.session)
        assertTrue(follower.turn!!.events.isEmpty())
        assertTrue(follower.past.isEmpty())
        assertNotNull(asked.single { it.first == "two" })
    }
}
