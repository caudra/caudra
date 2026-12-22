package ai.caudra.android.chat

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Test

internal fun promptProgress(processed: Long, total: Long = 10_000, cache: Long = 0) = JSONObject().put("event", JSONObject()
    .put("type", PROMPT_PROGRESS).put("processed", processed).put("total", total).put("cache", cache))

class PrefillTest {
    private var now = 0L
    private val transcript = Transcript(now = { now })

    private fun hear(processed: Long, at: Long, total: Long = 10_000, cache: Long = 0): Prefill? {
        now = at
        transcript.event(promptProgress(processed, total, cache))
        return transcript.prefill
    }

    @Test fun aCachedPrefixIsProgressButNeverSpeed() {
        val first = hear(3_000, 0, cache = 3_000)!!
        assertEquals(30, first.percent)
        assertNull(first.rate)
        assertNull(hear(3_100, 50, cache = 3_000)!!.rate)
        assertEquals("1.0k tok/s", hear(4_000, 1_000, cache = 3_000)!!.rate)
        val slower = hear(4_500, 2_000, cache = 3_000)!!
        assertEquals("850 tok/s", slower.rate)
        assertEquals(0, slower.startedAt)
        assertEquals("About 7 s left", slower.facts.last())
        assertFalse(transcript.changed)
    }

    @Test fun aNewRequestStartsItsOwnClockAndSpeed() {
        hear(1_000, 0)
        hear(2_000, 1_000)
        val shorter = hear(500, 2_000)!!
        assertEquals(2_000, shorter.startedAt)
        assertNull(shorter.rate)
        assertEquals(3_000, hear(600, 3_000, total = 20_000)!!.startedAt)
    }

    @Test fun answersResetsAndFinishedPromptsEndIt() {
        for (kind in listOf("agent_message_chunk", "agent_thought_chunk", "tool_call")) {
            hear(1_000, 0)
            transcript.apply(JSONObject().put("sessionUpdate", kind).put("toolCallId", "c"))
            assertNull(transcript.prefill)
        }
        hear(1_000, 0)
        assertNull(hear(0, 1, total = 0))
        hear(1_000, 0)
        assertNull(hear(10_000, 1))
        val kept = hear(1_000, 0)
        transcript.event(JSONObject("""{"event":{"type":"prompt_progress","processed":-1,"total":"9","cache":0}}"""))
        assertEquals(kept, transcript.prefill)
    }
}
