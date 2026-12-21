package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

internal fun chunk(kind: String, text: String, messageId: String? = null): JSONObject = JSONObject()
    .put("sessionUpdate", kind)
    .put("content", JSONObject().put("type", "text").put("text", text))
    .apply { messageId?.let { put("messageId", it) } }

class TranscriptTest {
    private val transcript = Transcript()

    private fun texts() = transcript.snapshot().map { (it as Message).role to it.text }

    private fun user(id: String, content: JSONObject) = chunk("user_message_chunk", "", id).put("content", content)

    private fun documents(id: String, vararg names: String): JSONObject {
        val files = JSONArray()
        for (name in names) files.put(JSONObject().put("filename", name).put("url", "attachment:opaque").put("page_count", 2))
        return chunk("user_message_chunk", "", id).put("_meta", JSONObject().put("caudra", JSONObject().put("documents", files)))
    }

    private fun result(output: JSONObject) = JSONObject()
        .put("sessionUpdate", "tool_call_update").put("toolCallId", "c").put("status", "completed")
        .put("_meta", JSONObject().put("caudra", JSONObject().put("output", output)))

    @Test fun compactedHistoryKeepsOneBoundaryAndDoesNotTreatItAsAMessage() {
        val seam = JSONObject("""{"sessionUpdate":"compaction_update","compactionId":"seam:a","_meta":{"caudra":{"transcriptSeam":true}}}""")
        val earlier = Transcript("50:")
        earlier.apply(chunk("user_message_chunk", "before"))
        earlier.apply(seam)
        transcript.apply(seam)
        transcript.apply(chunk("user_message_chunk", "after"))
        transcript.prepend(earlier)
        val entries = transcript.snapshot()
        assertEquals(3, entries.size)
        assertTrue(entries[1] is Compaction)
        assertEquals(entries.last().key, findInConversation(entries, "after", null)?.key)
    }

    @Test fun chunksOfOneMessageJoinAndRolesSplit() {
        transcript.apply(chunk("agent_message_chunk", "Hel", "m1"))
        transcript.apply(chunk("agent_thought_chunk", "hmm", "m1"))
        transcript.apply(chunk("agent_message_chunk", "lo", "m1"))
        transcript.apply(chunk("agent_message_chunk", "!"))
        transcript.apply(chunk("agent_message_chunk", " more"))
        assertEquals(listOf(Role.Agent to "Hello", Role.Thought to "hmm", Role.Agent to "! more"), texts())
    }

    @Test fun theServersEchoReplacesAPromptSentHere() {
        transcript.sent("p1", "hi")
        transcript.apply(chunk("user_message_chunk", "hi", "p1"))
        transcript.apply(chunk("user_message_chunk", " there", "p1"))
        assertEquals(listOf(Role.User to "hi there"), texts())
    }

    @Test fun documentOnlyEchoKeepsTheLocalPromptAndOtherLabels() {
        val files = listOf("Image: page.png", "Text file: notes.txt", "PDF: Q3 report.pdf")
        transcript.sent("p", "Check this", files)
        val expected = listOf(Role.User to "Check this\nImage: page.png\nText file: notes.txt\nPDF: Q3 report.pdf")
        assertEquals(expected, texts())
        repeat(2) { transcript.apply(documents("p", "Q3 report.pdf")) }
        assertEquals(expected, texts())
        transcript.withdraw("p")
        assertEquals(expected, texts())
    }

    @Test fun partialEchoesKeepPromptTextAndDoNotDuplicateAttachments() {
        transcript.sent("p", "Check", listOf("Image: page.png"))
        transcript.apply(chunk("user_message_chunk", "Check", "p"))
        assertEquals(listOf(Role.User to "Check\nImage: page.png"), texts())
        transcript.apply(user("p", JSONObject().put("type", "image")))
        transcript.sent("q", "", listOf("Image: page.png"))
        transcript.apply(user("q", JSONObject().put("type", "image")))
        transcript.withdraw("q")
        assertEquals(listOf(Role.User to "Check\nImage", Role.User to "Image"), texts())
    }

    @Test fun fullEchoAndReplayFoldTextResourcesImagesAndDocumentsIntoOneMessage() {
        transcript.sent("p", "Check", listOf("Text file: notes.txt", "Image: photo.png", "PDF: report.pdf"))
        val text = "Check\n--- attachment:one/Q3%20notes.txt ---\n![read](photo.png)\n--- attachment:two/a%2Bb.txt ---\nsecret"
        val image = JSONObject().put("type", "image").put("mimeType", "image/png").put("data", "encoded")
        repeat(2) {
            transcript.apply(chunk("user_message_chunk", text, "p"))
            transcript.apply(user("p", image))
            transcript.apply(documents("p", "report.pdf"))
            assertEquals(listOf(Role.User to "Check\nText file: Q3 notes.txt\nText file: a+b.txt\nImage\nPDF: report.pdf"), texts())
            transcript.clear()
            image.put("data", "").put("_meta", JSONObject().put("caudra", JSONObject().put("media", JSONObject().put("sha256", "opaque"))))
        }
    }

    @Test fun repeatedPromptsAndRepeatedImagesStayDistinct() {
        val image = JSONObject().put("type", "image").put("data", "encoded")
        for (id in listOf("one", "two")) {
            transcript.apply(chunk("user_message_chunk", "same", id))
            repeat(2) { transcript.apply(user(id, image)) }
        }
        repeat(2) { transcript.apply(chunk("user_message_chunk", "again")) }
        assertEquals(List(2) { Role.User to "same\nImage\nImage" } + List(2) { Role.User to "again" }, texts())
    }

    @Test fun mediaOnlyPromptsNeverExposeBlobsLinksOrEmbeddedText() {
        val pdf = JSONObject().put("mimeType", "application/pdf").put("blob", "encoded").put("uri", "attachment:pdf/a.pdf")
        val text = JSONObject().put("text", "private").put("uri", "attachment:text/notes.txt")
        for (resource in listOf(pdf, text)) transcript.apply(user("p", JSONObject().put("type", "resource").put("resource", resource)))
        transcript.apply(user("p", JSONObject().put("type", "resource_link").put("uri", "data:application/pdf;base64,encoded")))
        transcript.apply(documents("q", "other.pdf"))
        assertEquals(listOf(Role.User to "PDF: a.pdf\nText file: notes.txt\nFile", Role.User to "PDF: other.pdf"), texts())
    }

    @Test fun labelsAreBoundedAndCannotInjectMarkdownOrHiddenText() {
        transcript.sent("p", "Keep", listOf("Image: ![open](photo.png)", "[link](https://bad.test): x"))
        transcript.apply(chunk("user_message_chunk", "--- attachment:id/%5Bopen%5D(file) ---\nprivate", "q"))
        transcript.apply(documents("q", "name\u202Efdp", "a".repeat(5000), "<https://bad.test>"))
        assertEquals(listOf(Role.User to "Keep\nImage\nFile", Role.User to "Text file\nPDF\nPDF\nPDF"), texts())
        repeat(100) { transcript.apply(user("q", JSONObject().put("type", "image"))) }
        val shown = texts().last().second
        assertTrue(shown.length < 200 && shown.endsWith("More attachments…"))
    }

    @Test fun toolCallsUpdateInPlaceKeepingWhatTheUpdateLeavesOut() {
        transcript.apply(JSONObject().put("sessionUpdate", "tool_call").put("toolCallId", "c").put("title", "ls").put("kind", "execute").put("status", "pending"))
        transcript.apply(chunk("agent_message_chunk", "after"))
        transcript.apply(JSONObject().put("sessionUpdate", "tool_call_update").put("toolCallId", "c").put("status", "completed"))
        val call = transcript.snapshot().first() as ToolCall
        assertEquals(ToolCall("tool:c", "ls", "execute", ToolStatus.Done), call)
    }

    @Test fun resetDropsOnlyTheInterruptedReplyAndReindexesLaterRows() {
        transcript.sent("m", "prompt")
        transcript.apply(chunk("agent_thought_chunk", "draft", "m"))
        transcript.apply(chunk("agent_message_chunk", "failed", "m"))
        transcript.apply(chunk("agent_message_chunk", "next", "n"))
        val reset = JSONObject().put("event", JSONObject().put("type", "stream_reset").put("messageId", "m"))
        transcript.event(reset)
        transcript.snapshot()
        transcript.event(reset)
        assertFalse(transcript.changed)
        transcript.apply(chunk("agent_message_chunk", "!", "n"))
        transcript.apply(chunk("agent_message_chunk", "retry", "m"))
        assertEquals(listOf(Role.User to "prompt", Role.Agent to "next!", Role.Agent to "retry"), texts())
    }

    @Test fun shellTailGivesWayToTheFinalResultWithoutLosingTheCall() {
        transcript.apply(JSONObject().put("sessionUpdate", "tool_call").put("toolCallId", "c").put("title", "ls").put("kind", "execute"))
        val live = JSONObject().put("event", JSONObject().put("type", "shellOutput").put("toolCallId", "c").put("tail", "partial"))
        transcript.event(live)
        assertEquals("partial", (transcript.snapshot().single() as ToolCall).output)
        transcript.apply(result(JSONObject().put("Shell", JSONObject().put("model_text", "complete"))))
        transcript.event(live)
        val call = transcript.snapshot().single() as ToolCall
        assertEquals(ToolCall("tool:c", "ls", "execute", ToolStatus.Done, "complete"), call.copy(body = null))
        assertTrue(call.body is ToolBody.Shell)
    }

    @Test fun outputIsBoundedAndDeferredHandlesStayHidden() {
        transcript.apply(result(JSONObject().put("Plain", JSONObject().put("text", "a".repeat(10000)))))
        val text = (transcript.snapshot().single() as ToolCall).output.orEmpty()
        assertTrue(text.length <= 8192 && text.endsWith("…"))
        transcript.apply(result(JSONObject().put("deferred", true).put("bytes", 300000).put("handle", "opaque")))
        val call = transcript.snapshot().single() as ToolCall
        assertEquals("Large output", call.output)
        assertEquals(OutputRef("c", "opaque", 300000), call.deferred)
        transcript.apply(result(JSONObject().put("Plain", JSONObject().put("text", "updated"))))
        assertEquals(null, (transcript.snapshot().single() as ToolCall).deferred)
    }

    @Test fun snapshotsReportChangesAndTitles() {
        transcript.apply(JSONObject().put("sessionUpdate", "session_info_update").put("title", "Named"))
        assertFalse(transcript.changed)
        assertEquals("Named", transcript.title)
        transcript.apply(chunk("agent_message_chunk", "x"))
        assertTrue(transcript.changed)
        transcript.snapshot()
        assertFalse(transcript.changed)
    }
}
