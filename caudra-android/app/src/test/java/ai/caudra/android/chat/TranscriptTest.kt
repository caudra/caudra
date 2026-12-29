package ai.caudra.android.chat

import ai.caudra.android.spaces.SpaceBlock
import ai.caudra.android.spaces.spaceFixtures
import java.io.File
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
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

    private fun notice(id: String, text: String, tone: String = "info", observation: Boolean = true, slot: String? = null) = JSONObject().put("eventId", id)
        .put("event", JSONObject().put("type", "notice").put("tone", tone).put("text", text).put("observation", observation).putOpt("slot", slot))

    @Test fun quietNoticesStackAndCallsToAttentionStandAlone() {
        transcript.event(notice("a", "<system-reminder>\n# Long running shell\n\nIt runs since 10 minutes.\n</system-reminder>"))
        transcript.event(notice("b", "Files changed"))
        transcript.event(notice("c", "Out of accounts", tone = "warning"))
        transcript.event(notice("d", "Goal check 1", slot = "goal:1", observation = false))
        transcript.event(notice("e", "Goal met", tone = "success", slot = "goal:1", observation = false))
        val rows = transcript.snapshot().map { it as Notices }
        assertEquals(listOf(2, 1, 1), rows.map { it.items.size })
        assertEquals("Long running shell" to "It runs since 10 minutes.", noticeParts(rows[0].items[0].text))
        assertEquals("Background work" to "1 running", noticeParts("Background work\n<system-reminder>\n# Background work\n\n1 running\n</system-reminder>"))
        assertEquals(SystemNotice("Goal met", NoticeTone.Success), rows[2].items.single())
        assertEquals(rows[0].key, findInConversation(rows, "files changed", null)?.key)
    }

    @Test fun earlierPagesTellTheirNoticesAfterTheUpdateThatCarriesThem() {
        val carried = chunk("user_message_chunk", "hi", "u").put("_meta", JSONObject().put("caudra", JSONObject().put("notices", JSONArray().put(notice("history:n", "Reminder")))))
        val result = JSONObject().put("snapshotChanged", false).put("snapshotId", "v").put("start", 0).put("end", 2).put("total", 2)
            .put("prevCursor", JSONObject.NULL).put("updates", JSONArray().put(carried).put(chunk("agent_message_chunk", "hello", "a")))
        assertEquals(listOf("user:u", "notice:history:n", "agent:a"), History(2, "v").page(result).first.snapshot().map { it.key })
    }

    @Test fun aTurnSaysWhyItEndedAndDropsACompactionItNeverFinished() {
        fun event(type: String) = transcript.event(JSONObject().put("event", JSONObject().put("type", type)))
        event("compacting")
        assertFalse((transcript.snapshot().single() as Compaction).complete)
        event("compaction_done")
        assertTrue((transcript.snapshot().single() as Compaction).complete)
        event("compacting")
        transcript.turnEnded("p", "cancelled", null)
        transcript.turnEnded("q", null, "Overloaded")
        transcript.turnEnded("r", "end_turn", null)
        val told = transcript.snapshot().drop(1).map { (it as Notices).items.single() }
        assertEquals(listOf(SystemNotice("Stopped."), SystemNotice("Overloaded", NoticeTone.Error)), told)
    }

    @Test fun oldInlineToolImagesGiveUpTheirDataAndKeepTheirCaption() {
        fun image(id: String) = transcript.apply(JSONObject().put("sessionUpdate", "tool_call_update").put("toolCallId", id).put("status", "completed")
            .put("_meta", JSONObject().put("caudra", JSONObject().put("output", JSONObject().put("Image", JSONObject().put("text", id).put("source",
                JSONObject().put("type", "base64").put("media_type", "image/png").put("data", "A".repeat(6 * 1024 * 1024))))))))
        listOf("a", "b", "c").forEach(::image)
        val shown = transcript.snapshot().map { (it as ToolCall).body as ToolBody.Media }
        assertEquals(listOf("a", "b", "c"), shown.map { it.caption })
        assertEquals(listOf(false, true, true), shown.map { it.image != null })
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
        val files = listOf(SentFile(FileKind.Image, "page.png"), SentFile(FileKind.Text, "notes.txt"), SentFile(FileKind.Pdf, "Q3 report.pdf"))
        transcript.sent("p", "Check this", files)
        val expected = listOf(Role.User to "Check this\nImage: page.png\nText file: notes.txt\nPDF: Q3 report.pdf")
        assertEquals(expected, texts())
        repeat(2) { transcript.apply(documents("p", "Q3 report.pdf")) }
        assertEquals(expected, texts())
        transcript.withdraw("p")
        assertEquals(expected, texts())
    }

    @Test fun partialEchoesKeepPromptTextAndDoNotDuplicateAttachments() {
        val page = SentFile(FileKind.Image, "page.png")
        transcript.sent("p", "Check", listOf(page))
        transcript.apply(chunk("user_message_chunk", "Check", "p"))
        assertEquals(listOf(Role.User to "Check\nImage: page.png"), texts())
        transcript.apply(user("p", JSONObject().put("type", "image")))
        transcript.sent("q", "", listOf(page))
        transcript.apply(user("q", JSONObject().put("type", "image")))
        transcript.withdraw("q")
        assertEquals(listOf(Role.User to "Check\nImage", Role.User to "Image"), texts())
    }

    @Test fun fullEchoAndReplayFoldTextResourcesImagesAndDocumentsIntoOneMessage() {
        transcript.sent("p", "Check", listOf(SentFile(FileKind.Text, "notes.txt"), SentFile(FileKind.Image, "photo.png"), SentFile(FileKind.Pdf, "report.pdf")))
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

    private fun files(index: Int = 0) = (transcript.snapshot()[index] as Message).sent!!.files

    @Test fun sentFilesKeepLocalPreviewsUntilTheServerStoresThem() {
        val files = listOf(
            Attachment("i", "page.png", "image/png", "aW1n", 3), Attachment("t", "notes.txt", TEXT_TYPE, "hello", 5),
            Attachment("d", "report.pdf", PDF_TYPE, "cGRm", 3),
        ).map { it.sentFile() }
        transcript.sent("p", "Check", files = files)
        assertEquals(files, files())
        val hash = "ab".repeat(32)
        val update = documents("p", "report.pdf")
        update.getJSONObject("_meta").getJSONObject("caudra").getJSONArray("documents").getJSONObject(0)
            .put("stored", JSONObject().put("sha256", hash).put("bytes", 12 * 1024 * 1024))
        transcript.apply(update)
        val pdf = SentFile(FileKind.Pdf, "report.pdf", ToolImage.Stored(hash, 12 * 1024 * 1024), pages = 2)
        assertEquals(files.take(2) + pdf, files())
        assertEquals("Check", (transcript.snapshot().single() as Message).sent?.text)
    }

    @Test fun replayKeepsStoredImagesAndTextFileContents() {
        val hash = "ab".repeat(32)
        val media = JSONObject().put("caudra", JSONObject().put("media", JSONObject().put("sha256", hash).put("bytes", 42)))
        val long = "a".repeat(TEXT_PREVIEW_CHARS + 1)
        transcript.apply(chunk("user_message_chunk", "Check\n--- attachment:one/a.txt ---\nfirst\n\n--- attachment:two/b.txt ---\n$long", "p"))
        transcript.apply(user("p", JSONObject().put("type", "image").put("mimeType", "image/png").put("data", "").put("_meta", media)))
        assertEquals(listOf(
            SentFile(FileKind.Text, "a.txt", text = "first\n"),
            SentFile(FileKind.Text, "b.txt", text = long.dropLast(1), shortened = true),
            SentFile(FileKind.Image, media = ToolImage.Stored(hash, 42)),
        ), files())
    }

    @Test fun oldestInlinePreviewsGoFirstWhenTheChatHoldsTooMuch() {
        val image = SentFile(FileKind.Image, "page.png", ToolImage.Inline("a".repeat(6 * 1024 * 1024)))
        for (id in listOf("one", "two", "three")) transcript.sent(id, "", files = listOf(image))
        assertEquals(listOf(false, true, true), List(3) { files(it).single().previewable })
        assertEquals(Role.User to "Image: page.png", texts().first())
        transcript.withdraw("two")
        transcript.sent("four", "", files = listOf(image))
        assertEquals(listOf(false, true, true), List(3) { files(it).single().previewable })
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
        transcript.sent("p", "Keep", listOf(SentFile(FileKind.Image, "![open](photo.png)"), SentFile(FileKind.Other, "[link](https://bad.test): x")))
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

    @Test fun onlyASpaceThatBlocksOffersAllow() {
        fun call() = transcript.snapshot().single() as ToolCall
        fun offered(refusal: JSONObject?, provenance: JSONObject? = null): SpaceBlock? {
            val plain = JSONObject().put("text", "The space \"General\" blocks the tool shell").putOpt("lua_provenance", provenance)
            transcript.apply(result(JSONObject().put("Plain", if (refusal == null) plain else plain.put("state", JSONObject().put("refusal", refusal)))))
            return call().refusals.singleOrNull()
        }
        val forms = JSONArray(File(spaceFixtures, "refusals.json").readText()).let { rows -> List(rows.length()) { rows.getJSONObject(it) } }
        val (blocked, others) = forms.partition { it.getString("refusal") == "blocked" }
        for (form in blocked) {
            val block = offered(form)!!
            val body = JSONObject(block.body)
            assertEquals(form.getString("item"), block.item)
            assertEquals(setOf("part", "item"), body.keys().asSequence().toSet())
            assertEquals(form.getString("item"), body.getString("item"))
            assertEquals(form.get("part").toString(), body.get("part").toString())
            if (!form.optBoolean("reads")) assertEquals(listOf(block), block.offers)
        }
        assertEquals(listOf("read-only commands", "shell"), blocked.mapNotNull(::offered).single { it.shell }.offers.map { it.item })
        val blockedCall = others.mapNotNull(::offered).single()
        assertEquals("shell git push *" to "spc_00000000000000000000000001", blockedCall.item to blockedCall.space)
        val body = JSONObject(blockedCall.body).getJSONObject("call")
        assertEquals("shell" to "git push *", body.getString("tool") to body.getString("scope"))

        val shell = blocked.first()
        assertNull(offered(JSONObject(shell.toString()).put("by", JSONObject().put("task", "scout"))))
        assertNull(offered(shell, JSONObject().put("plugin", "notes")))
        assertNull(offered(null))
        assertFalse(call().opensByDefault())

        offered(shell)
        transcript.apply(JSONObject("""{"sessionUpdate":"tool_call_update","toolCallId":"c","status":"failed"}"""))
        assertEquals("shell", call().refusals.single().item)
        assertTrue(call().opensByDefault())
        transcript.apply(JSONObject("""{"sessionUpdate":"tool_call","toolCallId":"c","status":"in_progress","_meta":{"caudra":{"outcome":null}}}"""))
        assertTrue(call().refusals.isEmpty())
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
