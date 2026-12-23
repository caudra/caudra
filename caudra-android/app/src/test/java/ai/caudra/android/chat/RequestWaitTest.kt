package ai.caudra.android.chat

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class RequestWaitTest {
    private var now = 10_000L
    private val transcript = Transcript(now = { now })

    private fun hear(event: String) = transcript.event(JSONObject().put("event", JSONObject(event)))

    private fun sent(accepted: Boolean = false, elapsed: Long = 0) = hear(
        """{"type":"request_wait","wait":{"provider":"Anthropic","model":"claude-opus-5-6","accepted":$accepted,"elapsed_ms":$elapsed,"slow_after_ms":30000}}""",
    )

    private fun shown(at: Long) = transcript.wait?.words(at)?.let { "${it.stands} · ${it.time}" }

    @Test fun aWaitSaysWhereTheRequestStandsOnceItLasts() {
        sent()
        assertNull(shown(now + 1_999))
        assertEquals("Waiting for Anthropic · 6s", shown(now + 6_700))
        sent(accepted = true, elapsed = 8_000)
        assertEquals("Anthropic accepted the request · 14s", shown(now + 6_000))
        assertEquals("Anthropic is slow to respond · 1m 14s", shown(now + 66_000))
    }

    @Test fun aFailedRequestCountsDownUntilItIsSentAgain() {
        hear("""{"type":"retry","attempt":1,"message":"Anthropic is overloaded","delay_ms":12000}""")
        assertEquals("Anthropic is overloaded · retrying in 12s", shown(now))
        assertEquals("Anthropic is overloaded · retrying in 1s", shown(now + 11_999))
        assertEquals("Anthropic is overloaded · retrying now", shown(now + 12_000))
        sent()
        assertNull(shown(now))
    }

    @Test fun aSlowOrFailedRequestCanBeSentAgain() {
        sent()
        assertNull(transcript.wait?.words(now + 29_999)?.offer)
        assertEquals(WaitOffer.SendAgain, transcript.wait?.words(now + 30_000)?.offer)
        hear("""{"type":"retry","attempt":1,"message":"Anthropic is overloaded","delay_ms":12000}""")
        assertEquals(WaitOffer.RetryNow, transcript.wait?.words(now)?.offer)
        assertNull(transcript.wait?.words(now + 12_000)?.offer)
    }

    @Test fun outputAndTheServerEndIt() {
        for (kind in listOf("agent_message_chunk", "agent_thought_chunk", "tool_call")) {
            sent()
            transcript.apply(JSONObject().put("sessionUpdate", kind).put("toolCallId", "c"))
            assertNull(transcript.wait)
        }
        sent()
        hear("""{"type":"request_wait","wait":null}""")
        assertNull(transcript.wait)
    }

    @Test fun acceptingARequestKeepsHowMuchOfItsPromptIsRead() {
        sent()
        transcript.event(promptProgress(1_000))
        sent(accepted = true)
        assertEquals(1_000L, transcript.prefill?.processed)
        sent()
        assertNull(transcript.prefill)
    }
}
