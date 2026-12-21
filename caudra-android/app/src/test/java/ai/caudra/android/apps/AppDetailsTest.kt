package ai.caudra.android.apps

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

private const val NOW = 1_800_000_000_000L
private const val HOUR = 3_600_000L

class AppDetailsTest {
    private val app = parseApps(
        """{"apps":[{"name":"digest","description":"","revision":"rev1","ui":false,"tools":[],"health":"ok"}]}""",
    ).single()

    private fun schedule(name: String, cron: String, pausedAt: Long?) = JSONObject()
        .put("kind", "schedule").put("name", name).put("cron", cron).put("timezone", "UTC")
        .put("next", if (pausedAt == null) NOW + HOUR else JSONObject.NULL).put("active_since", NOW - HOUR)
        .put("paused_at", pausedAt ?: JSONObject.NULL).put("last", JSONObject.NULL)

    private fun detail(vararg triggers: JSONObject) = JSONObject("""{
        "name":"digest","description":"Morning \u202edigest","revision":"rev1","activated_at":${NOW - 2 * HOUR},
        "ui":false,"shadowed":false,"health":"needs_setup","changes_at":null,"last_run":null,
        "running":{"run":"r1","tool":"collect","status":"started","principal":"trigger","started_at":${NOW - HOUR},"finished_at":null},
        "reasons":[
            {"kind":"unbound","role":"tracker","service":"jira"},
            {"kind":"run_failed","run":"r0","tool":"collect","status":"refused","error":"read_only","finished_at":null},
            {"kind":"from_the_future"}
        ],
        "tools":[],"revisions":[{"revision":"rev1","published_at":0,"state_version":1,"active":true}],
        "bindings":[{"role":"notes","service":"mcp","connection":"notes_server","label":"","identity":"",
            "methods":["read","append*"],"granted_at":${NOW - HOUR},"status":"changed"}],
        "state":{"bytes":1536,"limit":1048576}
    }""").put("triggers", triggers.fold(JSONArray()) { rows, row -> rows.put(row) })

    private fun parsed(vararg triggers: JSONObject) = parseDetail(detail(*triggers).toString(), app, NOW)

    @Test fun detailIsBoundToTheShownAppAndRevision() {
        val json = detail()
        assertThrows(RevisionChanged::class.java) { parseDetail(json.put("revision", "rev2").toString(), app, NOW) }
        assertThrows(IllegalArgumentException::class.java) {
            parseDetail(json.put("revision", "rev1").put("name", "other").toString(), app, NOW)
        }
        assertThrows(IllegalArgumentException::class.java) {
            parseDetail(detail(schedule("../x", "0 8 * * *", null)).toString(), app, NOW)
        }
        val twice = schedule("daily", "0 8 * * *", null)
        assertThrows(IllegalArgumentException::class.java) { parseDetail(detail(twice, twice).toString(), app, NOW) }
        assertThrows(IllegalArgumentException::class.java) { parsed(twice.put("kind", "unknown")) }
        assertThrows(IllegalArgumentException::class.java) { parsed(twice.put("kind", "schedule").apply { remove("paused_at") }) }
    }

    @Test fun detailExplainsHealthConnectionsAndStateWithoutHiddenText() {
        val detail = parsed()
        assertEquals("Morning \\u202edigest", detail.description)
        assertEquals(Health.NeedsSetup, detail.health)
        assertEquals("Role tracker has no jira connection", detail.reasons[0].title)
        assertEquals("collect was refused: a read-only tool tried to write", detail.reasons[1].title)
        assertEquals(3, detail.reasons.size)
        assertEquals(Running("collect", NOW - HOUR), detail.running)
        val binding = detail.bindings.single()
        assertEquals(BindingStatus.Changed, binding.status)
        assertTrue(binding.evidence.startsWith("notes_server · mcp"))
        assertTrue(binding.evidence.endsWith("Access: read, append (writes)"))
        assertEquals("2 KiB", byteSize(detail.stateBytes))
        assertEquals("1.0 MiB", byteSize(detail.stateLimit))
    }

    @Test fun triggersShowScheduleStateAndLastOccurrence() {
        val last = JSONObject().put("scheduled_for", NOW - HOUR).put("status", "limited")
        val webhook = JSONObject().put("kind", "webhook").put("name", "push").put("secret", "hook_key").put("scheme", "github")
            .put("next", JSONObject.NULL).put("active_since", 0).put("paused_at", NOW - HOUR).put("last", last)
        val (daily, hook) = parsed(schedule("daily", "30 8 * * 1-5", null), webhook).triggers
        assertEquals("Weekdays at 08:30, UTC", daily.schedule)
        assertFalse(daily.paused)
        assertNull(hook.schedule)
        assertTrue(hook.paused)
        assertEquals(LastFired(NOW - HOUR, Occurrence.Limited), hook.last)
        assertFalse(hook.toString().contains("hook_key"))
    }

    @Test fun pauseActsOnlyOnTheStateTheUserSaw() {
        val shown = parsed(schedule("morning", "0 8 * * *", null), schedule("evening", "0 20 * * *", NOW))
        assertEquals("/api/apps/digest/triggers/morning/pause", pausePath(app, shown, shown, true, "morning"))
        assertEquals("/api/apps/digest/triggers/evening/resume", pausePath(app, shown, shown, false, "evening"))
        assertEquals("/api/apps/digest/triggers/pause", pausePath(app, shown, shown, true, null))
        val movedOn = parsed(schedule("morning", "0 8 * * *", NOW), schedule("evening", "0 20 * * *", NOW))
        assertNull(pausePath(app, shown, movedOn, true, "morning"))
        val renamed = parsed(schedule("morning", "0 8 * * *", null), schedule("night", "0 20 * * *", NOW))
        assertNull(pausePath(app, shown, renamed, true, null))
        assertThrows(IllegalArgumentException::class.java) { pausePath(app, shown, shown, true, "evening") }
        assertThrows(IllegalArgumentException::class.java) { pausePath(app, shown, shown, false, "missing") }
        val allPaused = parsed(schedule("morning", "0 8 * * *", NOW))
        assertThrows(IllegalArgumentException::class.java) { pausePath(app, allPaused, allPaused, true, null) }
    }

    @Test fun schedulesAndTimesReadAsWords() {
        assertEquals("Every 15 minutes", scheduleText("*/15 * * * *", null))
        assertEquals("Every hour at :05", scheduleText("5 * * * *", null))
        assertEquals("Every 6 hours at :00, Europe/Berlin", scheduleText("0 */6 * * *", "Europe/Berlin"))
        assertEquals("Every Sunday at 09:00", scheduleText("0 9 * * 0,7", null))
        assertEquals("Every Friday at 12:00, UTC", scheduleText("0 12 * * fri", "UTC"))
        assertEquals("Weekdays at 08:15", scheduleText("15 8 * * MON-FRI", null))
        assertEquals("Monday, Wednesday and Friday at 07:15", scheduleText("15 7 * * 1,3,5", null))
        assertEquals("Day 1 of every month at 00:00", scheduleText("0 0 1 * *", null))
        assertEquals("Cron 0 0 1 1 *", scheduleText("0 0 1 1 *", null))
        assertEquals("now", relativeTime(NOW + 500, NOW))
        assertEquals("in 1 hour", relativeTime(NOW + HOUR, NOW))
        assertEquals("yesterday", relativeTime(NOW - 30 * HOUR, NOW))
        assertEquals("1,200 days ago", relativeTime(NOW - 1200 * 24 * HOUR, NOW))
    }
}
