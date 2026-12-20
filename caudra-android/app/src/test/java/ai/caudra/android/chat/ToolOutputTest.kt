package ai.caudra.android.chat

import kotlinx.coroutines.test.runTest
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ToolOutputTest {
    private val ref = OutputRef("tool", "h", 3)

    private fun page(text: String) = JSONObject().put("bytes", ref.bytes).put("handle", ref.handle)
        .put("offset", 0).put("nextOffset", JSONObject.NULL).put("text", text)

    @Test fun offsetsAreUtf8BoundariesAndEveryPageNamesTheSameCall() = runTest {
        val first = "a".repeat(65535)
        val last = "界\n"
        val large = ref.copy(bytes = first.length + last.encodeToByteArray().size)
        val offsets = mutableListOf<Int>()
        val buffer = large.fetch("session") { request ->
            assertEquals("session", request.getString("sessionId"))
            assertEquals(ref.call, request.getString("toolCallId"))
            assertEquals(ref.handle, request.getString("handle"))
            assertEquals(65536, request.getInt("limit"))
            val offset = request.getInt("offset")
            offsets += offset
            val reply = if (offset == 0) page(first).put("nextOffset", first.length) else page(last).put("offset", offset)
            reply.put("bytes", large.bytes)
        }
        assertEquals(listOf(0, first.length), offsets)
        assertEquals(first + last, buffer.readUtf8())
    }

    @Test fun differentStaleOrPartialPagesFailClosed() = runTest {
        for (invalid in listOf(
            page("界").put("handle", "replacement"), page("界").put("offset", 1), page("界").put("bytes", 4),
            page("ab"), page("abcd"), page("界").put("nextOffset", 0), page("界").put("nextOffset", 3),
            page("界").apply { remove("nextOffset") }, page("\uD800"),
        )) assertTrue(runCatching { ref.fetch("s") { invalid } }.isFailure)
    }

    @Test fun oversizeNeverReadsEvenTheFirstPage() = runTest {
        var calls = 0
        val result = runCatching { ref.copy(bytes = MAX_OUTPUT_BYTES + 1).fetch("s") { calls++; page("abc") } }
        assertTrue(result.isFailure)
        assertEquals(0, calls)
    }
}
