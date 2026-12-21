package ai.caudra.android.apps

import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withContext
import kotlinx.coroutines.yield
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Test

class AppRunsTest {
    private fun row(id: String, status: RunStatus = RunStatus.Completed) = AppRun(id, "save", status, "Trigger", 1L)

    @Test fun readsOnlyDisplayFieldsAndPrefersFinishTime() {
        val page = parseRuns("""{"runs":[
            {"run":"d","tool":"save","status":"started","principal":"session","started_at":10,"finished_at":null},
            {"run":"c","tool":"list","status":"completed","principal":"device","started_at":8,"finished_at":9},
            {"run":"b","tool":"save","status":"failed","principal":"command_line","started_at":4,"finished_at":7,
             "principal_id":"private","outcome":{"error":{"message":"private"}},"effects":[{"url":"private"}]},
            {"run":"a","tool":"list","status":"refused","principal":"trigger","started_at":1,"finished_at":2},
            {"run":"a","tool":"list","status":"started","principal":"trigger","started_at":1,"finished_at":null}
        ],"next":"a"}""")
        assertEquals(listOf("Started", "Completed", "Failed", "Refused"), page.runs.map { it.status.label })
        assertEquals(listOf("Chat session", "Paired device", "Command line", "Trigger"), page.runs.map { it.principal })
        assertEquals(listOf(10L, 9L, 7L, 2L), page.runs.map { it.at })
        assertEquals(listOf("save", "list", "save", "list"), page.runs.map { it.tool })
        assertEquals("a", page.next)
    }

    @Test fun uncertainEffectsAndMissingOutcomesAreNotReportedAsDefinite() {
        val page = parseRuns("""{"runs":[
            {"run":"b","tool":"save","status":"completed","principal":"device","started_at":3,"effects":[{"kind":"write","outcome":"unknown"}]},
            {"run":"a","tool":"save","status":"failed","principal":"device","started_at":1,"outcome":{"error":{"kind":"unknown_outcome"}}}
        ],"next":null}""")
        assertEquals(listOf(RunStatus.Unknown, RunStatus.Unknown), page.runs.map { it.status })
    }

    @Test fun neverEchoesUnrecognizedLabelsOrInvalidToolNames() {
        val run = parseRuns("""{"runs":[{"run":"a","tool":"<b>private</b>","status":"private",
            "principal":"private","started_at":1,"finished_at":null}],"next":null}""").runs.single()
        assertEquals("Unknown tool", run.tool)
        assertEquals(RunStatus.Unknown, run.status)
        assertEquals("Unknown caller", run.principal)
    }

    @Test fun aCursorCannotAddQueryParameters() {
        val app = AppSummary("counter", "", "v1", false, Health.Ok, null, emptyList())
        assertEquals("/api/apps/counter/runs?limit=25", app.runsPath(null))
        assertEquals("${app.runsPath(null)}&before=a%2Bb%26limit%3D500", app.runsPath("a+b&limit=500"))
        assertThrows(IllegalArgumentException::class.java) { parseRuns("""{"runs":[],"next":""}""") }
    }

    @Test fun refreshingWhilePagingKeepsTheTailAndReplacesOnlyFreshRows() = runTest {
        val older = CompletableDeferred<RunPage>()
        var first = true
        val history = RunHistory { before ->
            when {
                before != null -> older.await()
                first -> RunPage(listOf(row("c", RunStatus.Started), row("b")), "b")
                else -> RunPage(listOf(row("d"), row("c")), "c")
            }
        }
        history.load()
        first = false
        val paging = launch { history.load("b") }
        yield()
        val refresh = launch { history.load() }
        yield()
        older.complete(RunPage(listOf(row("b", RunStatus.Started), row("a")), "a"))
        paging.join()
        refresh.join()
        assertEquals(listOf("d", "c", "b", "a"), history.page.runs.map { it.id })
        assertEquals(listOf(RunStatus.Completed), history.page.runs.map { it.status }.distinct())
        assertEquals("a", history.page.next)
    }

    @Test fun aGapStartsOverAndIgnoresAnOldCursor() = runTest {
        val replies = listOf(RunPage(listOf(row("a")), "a"), RunPage(listOf(row("z")), "z")).iterator()
        val history = RunHistory { replies.next() }
        history.load()
        history.load()
        history.load("a")
        assertNull(history.failure)
        assertEquals("z", history.page.runs.single().id)
        assertEquals("z", history.page.next)
    }

    @Test fun cancellationDiscardsEvenALateSuccessfulReply() = runTest {
        val late = CompletableDeferred<RunPage>()
        val history = RunHistory { withContext(NonCancellable) { late.await() } }
        val original = history.page
        val request = launch { history.load() }
        yield()
        request.cancel()
        late.complete(RunPage(listOf(row("late"))))
        request.join()
        assertSame(original, history.page)
        assertNull(history.failure)
        assertFalse(history.loading)
    }

    @Test fun failedOrStalledPagingKeepsTheListAndCanRetry() = runTest {
        val original = RunPage(listOf(row("b")), "b")
        var reply: RunPage? = original
        val history = RunHistory { reply ?: throw IOException() }
        history.load()
        history.load("b")
        assertEquals(RunFailure.Older, history.failure)
        reply = null
        history.load()
        assertEquals(RunFailure.Refresh, history.failure)
        assertSame(original, history.page)
        reply = RunPage(listOf(row("a")))
        history.load("b")
        assertNull(history.failure)
        assertNull(history.page.next)
        assertEquals(listOf("b", "a"), history.page.runs.map { it.id })
    }

    @Test fun theBoundKeepsTheNewestRowsAfterPagingAndRefreshing() {
        val loaded = RunPage(List(MAX_RECENT_RUNS - 1) { row("id$it") }, "tail")
        val full = loaded.merge("tail", RunPage(listOf(row("last"), row("extra")), "extra"))
        assertEquals("last", full.runs.last().id)
        assertNull(full.next)
        val refreshed = full.merge(null, RunPage(listOf(row("new"), row("id0")), "id0"))
        assertEquals(MAX_RECENT_RUNS, refreshed.runs.size)
        assertEquals("new", refreshed.runs.first().id)
        assertEquals(loaded.runs.last(), refreshed.runs.last())
        assertNull(refreshed.next)
    }
}
