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

private data class Look(val session: String, val started: Long?, val seen: Long, val after: Long)

@OptIn(ExperimentalCoroutinesApi::class)
class TurnFollowerTest {
    private val finished = TurnStatus.Ended(TurnEnd.Finished)
    private val asked = mutableListOf<Look>()
    private val ended = mutableListOf<String>()
    private val answers = ArrayDeque<suspend () -> TurnView>()
    private val follower = TurnFollower({
        asked += Look(it.session, it.started, it.revision, it.next)
        answers.removeFirstOrNull()?.invoke() ?: awaitCancellation()
    }, ended = ended::add)

    private fun view(revision: Long, text: String, next: Long, status: TurnStatus = TurnStatus.Running, session: String = "s", started: Long = 1) =
        TurnView(session, started, status, listOf(TurnEvent.Said(text)), next, revision, emptyList())

    private fun text() = follower.turn!!.events.filterIsInstance<TurnEvent.Said>().joinToString("") { it.text }

    @Test fun eventsPageByWhatTheHubCountsUntilTheTurnEnds() = runTest {
        answers += { view(5, "b", 7) }
        answers += { view(6, "c", 9, finished) }
        follower.follow(view(2, "a", 4), "prompt")
        backgroundScope.launch { follower.run() }
        runCurrent()
        assertEquals(listOf(Look("s", 1, 2, 4), Look("s", 1, 5, 7)), asked)
        assertEquals("abc", text())
        assertEquals("prompt", follower.turn?.prompt)
        assertEquals(listOf("s"), ended)
    }

    @Test fun anotherTurnOfTheSessionStartsFromNothing() = runTest {
        answers += { view(9, "new ", 6, started = 2) }
        answers += { view(10, "answer", 7, finished, started = 2) }
        follower.follow(view(8, "old", 6), "prompt")
        backgroundScope.launch { follower.run() }
        runCurrent()
        assertEquals(listOf(Look("s", 1, 8, 6), Look("s", 2, 9, 6)), asked)
        assertEquals(listOf("prompt"), follower.past.map { it.prompt })
        assertNull(follower.turn?.prompt)
        assertEquals("new answer", text())
    }

    @Test fun aSessionThatAnswersAgainShowsAnEndedTurnOnce() = runTest {
        answers += { view(3, "", 4, finished) }
        follower.follow(view(3, "a", 4, finished), "prompt")
        backgroundScope.launch { follower.run() }
        follower.attach("s")
        runCurrent()
        assertEquals(listOf(Look("s", 1, 3, 4)), asked)
        assertTrue(follower.past.isEmpty())
        assertEquals("a", text())
        assertFalse(follower.turn!!.running)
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
        assertNotNull(asked.single { it.session == "two" })
    }
}
