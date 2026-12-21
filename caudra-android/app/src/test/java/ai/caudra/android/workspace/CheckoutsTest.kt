package ai.caudra.android.workspace

import ai.caudra.android.network.Session
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val PROJECTS = """[
    {"id":"a","name":"Notes","root":"/work","worktrees":null},
    {"id":"b","name":"Phone","root":"/work/app","worktrees":[
        {"id":"c","root":"/work/app","branch":"main","main":true},
        {"id":"d","root":"/other","branch":null,"sessions":[{"id":"moved"}]}
    ]}
]"""

class CheckoutsTest {
    private val places = parsePlaces(PROJECTS, "self", "Desktop")
    private val catalog = Catalog(places)
    private val row = Session("s", "self", "Title", "app", "", "idle", 0, cwd = "/work/app/src")

    @Test fun membershipBeatsLongestRootAndNeverCrossesMachines() {
        assertEquals(3, places.size)
        assertEquals("c", catalog.forSession(row)?.tree)
        assertEquals("a", catalog.forSession(row.copy(cwd = "/work/apple"))?.project)
        assertNull(catalog.forSession(row.copy(cwd = "/workspace")))
        assertEquals("d", catalog.forSession(row.copy(id = "moved"))?.tree)
        assertNull(catalog.forSession(row.copy(node = "other", id = "moved")))
        assertTrue(places[1].matches("MAIN"))
        assertTrue(places[2].matches("desk"))
        assertTrue(places[2].matches("/other"))
        assertNotEquals(places[1].key, places[1].copy(branch = "feature").key)
    }

    @Test fun detachedSourcesSendExplicitNullAndNoEmptyOverrides() {
        val request = Fresh().request(places.last())
        assertEquals("d", request.getString("source"))
        assertTrue(request.has("expected_branch") && request.isNull("expected_branch"))
        assertFalse(request.has("branch"))
        assertFalse(request.has("base"))
    }

    @Test fun missingOrMovedTargetsNeverFallBackToAnotherCheckout() = runTest {
        assertTrue(places[1].available { PROJECTS })
        assertFalse(places[1].available { PROJECTS.replace("main", "other") })
        assertFalse(places[1].available { PROJECTS.replace("/work/app", "/work/moved") })
        assertFalse(places[1].available { "[]" })
    }
}
