package ai.caudra.android.notifications

import java.util.Calendar
import java.util.TimeZone
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

private const val BASE = "/api/devices/self/notifications"
private const val INITIAL = """{"quiet_hours":null,"completions":"sound","sessions":[]}"""

@OptIn(ExperimentalCoroutinesApi::class)
class AlertSettingsTest {
    @Test fun changingTimeZoneKeepsTheLocalTimesAndCompletionChoice() = runTest {
        val calls = mutableListOf<String>()
        val settings = AlertSettings(this) { method, path, body ->
            calls.add("$method $path")
            body?.toString() ?: """{"quiet_hours":{"start":1320,"end":420,"time_zone":"UTC"},"completions":"digest","sessions":[]}"""
        }
        settings.refresh("Europe/Berlin")
        runCurrent()
        assertEquals(listOf("GET $BASE", "PUT $BASE"), calls)
        assertEquals(Policy(Hours(1320, 420, "Europe/Berlin"), Completion.Digest), settings.alerts?.policy)
        settings.save(Policy(null, Completion.Silent))
        runCurrent()
        assertEquals(Policy(null, Completion.Silent), settings.alerts?.policy)
    }

    @Test fun muteAndUndoOnlyAffectTheSelectedNode() = runTest {
        val settings = AlertSettings(this) { _, path, body ->
            if (body == null) JSONObject(INITIAL).apply {
                getJSONArray("sessions").put(Silence(muted = true).body().put("node", "other").put("session", "chat"))
            }.toString() else {
                assertEquals("$BASE/self/chat", path)
                body.put("node", "self").put("session", "chat").toString()
            }
        }
        val key = "self" to "chat"
        settings.refresh()
        runCurrent()
        settings.change(key, Silence(muted = true)) {}
        runCurrent()
        assertEquals(2, settings.alerts?.sessions?.size)
        settings.change(key, Silence()) {}
        runCurrent()
        assertEquals(setOf("other" to "chat"), settings.alerts?.sessions?.keys)
    }

    @Test fun rejectsMismatchedAcknowledgementAndWaitsForReload() = runTest {
        val settings = AlertSettings(this) { _, _, body ->
            body?.put("node", "other")?.put("session", "chat")?.toString() ?: INITIAL
        }
        settings.refresh()
        runCurrent()
        var saved = false
        settings.change("self" to "chat", Silence(muted = true)) { saved = true }
        runCurrent()
        assertFalse(saved)
        assertNull(settings.alerts)
        assertNotNull(settings.problem)
        settings.refresh()
        runCurrent()
        assertNull(settings.problem)
        assertNotNull(settings.alerts)
    }

    @Test fun morningFollowsTheLocalCalendarAcrossDaylightSaving() {
        val zone = TimeZone.getTimeZone("Europe/Berlin")
        val date = Calendar.getInstance(zone).apply { clear(); set(2026, Calendar.MARCH, 28, 8, 0) }
        assertEquals(23 * 3_600_000L, tomorrowMorning(date.timeInMillis, zone) - date.timeInMillis)
        assertThrows(IllegalArgumentException::class.java) { Hours(0, 0, "UTC") }
        assertThrows(IllegalArgumentException::class.java) { Hours(0, 1440, "UTC") }
    }
}
