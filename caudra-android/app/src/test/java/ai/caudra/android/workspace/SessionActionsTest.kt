package ai.caudra.android.workspace

import ai.caudra.android.network.Session
import java.io.IOException
import kotlinx.coroutines.test.runTest
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

private val row = Session("session", "self", "Review", "repo", "", "idle", 0, cwd = "/repo")

private fun placement(id: String = row.id, order: Long? = null, archived: Boolean = false) = JSONObject()
    .put("id", id).put("pinned", order != null).put("pinOrder", order ?: JSONObject.NULL)
    .put("archivedAt", if (archived) 1_800_000_000L else JSONObject.NULL)

class SessionActionsTest {
    @Test fun pinLeavesOrderToServerAndUndoUnpinRestoresPreviousPosition() = runTest {
        val sent = mutableListOf<JSONObject>()
        val order = -4_000_000_000L
        val actions = SessionActions { path, body ->
            assertEquals("/api/n/self/sessions/session", path)
            sent.add(body)
            placement(order = order.takeIf { body.getBoolean("pinned") }).toString()
        }
        actions.pin(row, true)
        val pinned = row.copy(pinned = true, pinOrder = order)
        actions.pin(pinned, false)
        actions.pin(pinned, true)
        assertEquals(listOf(true, false, true), sent.map { it.getBoolean("pinned") })
        assertEquals(listOf(1, 1, 2), sent.map { it.length() })
        assertEquals(order, sent.last().getLong("pinOrder"))
    }

    @Test fun archiveAndRestoreTargetOnlyTheSelectedLinkedSession() = runTest {
        val linked = row.copy(id = "a/b? c", node = "node+1", pinned = true, pinOrder = 0L)
        val changes = mutableListOf<Boolean>()
        val actions = SessionActions { path, body ->
            assertEquals("/api/n/node%2B1/sessions/a%2Fb%3F%20c", path)
            assertEquals(1, body.length())
            val archived = body.getBoolean("archived")
            changes.add(archived)
            placement(linked.id, linked.pinOrder, archived).toString()
        }
        actions.archive(linked, true)
        actions.archive(linked, false)
        assertEquals(listOf(true, false), changes)
    }

    @Test fun restoreRequiresAnExplicitNullArchiveTimeForTheRightSession() = runTest {
        val replies = listOf(
            "not JSON", placement("other").toString(), placement(archived = true).toString(),
            placement().apply { remove("archivedAt") }.toString(), placement().put("archivedAt", "null").toString(),
        )
        for (reply in replies) {
            val actions = SessionActions { _, _ -> reply }
            assertTrue(runCatching { actions.archive(row, false) }.exceptionOrNull() is IOException)
        }
    }

    @Test fun undoUnpinRejectsAnUnchangedOrReorderedPin() = runTest {
        val pinned = row.copy(pinned = true, pinOrder = 5L)
        for (reply in listOf(placement(), placement(order = 3L), placement(order = 5L).put("pinned", false))) {
            val actions = SessionActions { _, _ -> reply.toString() }
            assertTrue(runCatching { actions.pin(pinned, true) }.exceptionOrNull() is IOException)
        }
    }

    @Test fun missingOrRelativePathSegmentsNeverReachTheServer() = runTest {
        val actions = SessionActions { _, _ -> error("Unexpected session change") }
        for (invalid in listOf(row.copy(id = ""), row.copy(id = ".."), row.copy(node = "."))) {
            assertTrue(runCatching { actions.archive(invalid, true) }.exceptionOrNull() is IOException)
        }
    }
}
