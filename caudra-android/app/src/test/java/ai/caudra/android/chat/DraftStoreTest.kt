package ai.caudra.android.chat

import java.io.IOException
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val ROUTE = "self/session"
private const val OTHER = "self/other"

private class MemoryFile(var text: String? = null) : DraftFile {
    var writes = 0
    var erased = false
    var failing = false

    override fun read() = if (failing) throw IOException() else JSONArray(text ?: "[]")

    override fun write(rows: JSONArray) {
        if (failing) throw IOException()
        writes++
        text = rows.toString().takeIf { rows.length() > 0 }
    }

    override fun erase() {
        erased = true
        text = null
    }
}

class DraftStoreTest {
    private val file = readAttachment("notes.txt", "remember this".byteInputStream())

    private fun TestScope.drafts(disk: MemoryFile, clock: () -> Long = { testScheduler.currentTime }) =
        DraftStore(disk, StandardTestDispatcher(testScheduler), clock)

    @Test fun draftsAndAttachmentsSurviveReopeningAfterBurstsOfEdits() = runTest {
        val disk = MemoryFile()
        val store = drafts(disk)
        store[ROUTE] = Draft("h")
        store[ROUTE] = Draft("hello", listOf(file))
        advanceUntilIdle()
        assertEquals(1, disk.writes)
        val reopened = drafts(disk)
        assertEquals(Draft("hello", listOf(file)), reopened[ROUTE])
        assertEquals(setOf(ROUTE), reopened.saved.value)
    }

    @Test fun clearingAfterSendRemovesTheSavedDraft() = runTest {
        val disk = MemoryFile()
        val store = drafts(disk)
        store[ROUTE] = Draft("queued")
        store[OTHER] = Draft("kept")
        advanceUntilIdle()
        store[ROUTE] = Draft()
        advanceUntilIdle()
        assertEquals(setOf(OTHER), store.saved.value)
        assertNull(drafts(disk)[ROUTE])
        assertEquals(Draft("kept"), drafts(disk)[OTHER])
    }

    @Test fun forgettingErasesTheFileAndIgnoresLateEdits() = runTest {
        val disk = MemoryFile()
        val store = drafts(disk)
        store[ROUTE] = Draft("secret")
        advanceUntilIdle()
        store.forget()
        store[ROUTE] = Draft("late")
        store.flush()
        advanceUntilIdle()
        assertTrue(disk.erased)
        assertNull(disk.text)
        assertEquals(emptySet<String>(), store.saved.value)
    }

    @Test fun malformedRowsAreDroppedWithoutLosingValidOnes() = runTest {
        val valid = JSONObject().put("route", ROUTE).put("at", 1).put("text", "fine").put("files", JSONArray())
        val forged = JSONObject(file.encode().toString()).put("size", file.size + 1)
        val tampered = JSONObject().put("route", OTHER).put("at", 1).put("text", "").put("files", JSONArray().put(forged))
        val disk = MemoryFile(JSONArray().put(valid).put(tampered).put("not a row").toString())
        assertEquals(setOf(ROUTE), drafts(disk).apply { load() }.saved.value)
        assertNull(drafts(MemoryFile("not json"))[ROUTE])
    }

    @Test fun onlyTheNewestDraftsAreKept() = runTest {
        val disk = MemoryFile()
        var now = 0L
        val store = drafts(disk) { now++ }
        repeat(MAX_DRAFTS + 6) { store["self/$it"] = Draft("draft $it") }
        advanceUntilIdle()
        val kept = requireNotNull(drafts(disk).apply { load() }.saved.value)
        assertEquals(MAX_DRAFTS, kept.size)
        assertTrue("self/${MAX_DRAFTS + 5}" in kept && "self/5" !in kept)
    }

    @Test fun anUnreadableStoreIsNeverOverwrittenByANewDraft() = runTest {
        val disk = MemoryFile()
        drafts(disk)[ROUTE] = Draft("saved")
        advanceUntilIdle()
        disk.failing = true
        val store = drafts(disk)
        store[OTHER] = Draft("temporary")
        disk.failing = false
        advanceUntilIdle()
        assertEquals(DraftProblem.Read, store.problem.value)
        assertEquals(Draft("temporary"), store[OTHER])
        assertEquals(Draft("saved"), drafts(disk)[ROUTE])
    }

    @Test fun aFailedWriteIsRetriedOnTheNextFlush() = runTest {
        val disk = MemoryFile()
        val store = drafts(disk)
        store[ROUTE] = Draft("pending")
        disk.failing = true
        advanceUntilIdle()
        assertEquals(DraftProblem.Write, store.problem.value)
        disk.failing = false
        store.flush()
        advanceUntilIdle()
        assertNull(store.problem.value)
        assertEquals(Draft("pending"), drafts(disk)[ROUTE])
    }
}
