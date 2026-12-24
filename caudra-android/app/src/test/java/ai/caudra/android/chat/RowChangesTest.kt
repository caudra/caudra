package ai.caudra.android.chat

import kotlin.io.encoding.Base64
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private val EVERYTHING = listOf(FORK_FEATURE, REWIND_FEATURE, RETRY_FEATURE, REVERT_FEATURE, REVERT_AT_FEATURE, UNREVERT_FEATURE)

class RowChangesTest {
    private val id = MessageIds.next()
    private val first = Message("user:${MessageIds.next()}", Role.User, "First")
    private val prompt = Message("user:$id", Role.User, "Second")
    private val reply = Message("agent:$id", Role.Agent, "Reply")
    private val idle = ChatState(Phase.Ready, "s", entries = listOf(first, prompt, reply), features = EVERYTHING)

    private fun call(status: ToolStatus) = ToolCall("tool:call:1", "Read", "read", status)

    @Test fun onlyRowsTheServerCanFindAreAnchors() {
        fun fields(entry: Entry) = entry.anchor()!!.let { at -> at.keys().asSequence().associateWith(at::get) }
        assertEquals(mapOf("messageId" to id, "role" to "user"), fields(prompt))
        assertEquals(mapOf("messageId" to id, "role" to "thought", "part" to 2), fields(Message("thought:$id:thought:2", Role.Thought, "Hm")))
        assertEquals(mapOf("toolCallId" to "call:1"), fields(call(ToolStatus.Failed)))
        for (entry in listOf(call(ToolStatus.Running), call(ToolStatus.Failed).copy(outcome = CANCELLED), Message("thought:$id", Role.Thought, "Hm"), Message("agent:$id:thought:1", Role.Agent, "Hm"),
            Message("agent#1", Role.Agent, "Hm"), Message("user:elsewhere", Role.User, "Hm"), Compaction("compaction:1"), Notices("notice:$id", emptyList()))) {
            assertNull(entry.key, entry.anchor())
        }
    }

    @Test fun aRowOffersWhatTheSessionListsAndItsStateAllows() {
        assertEquals(listOf(RowChange.Edit, RowChange.Retry, RowChange.ForkBefore, RowChange.Revert), idle.rowChanges(prompt))
        assertEquals(listOf(RowChange.Edit, RowChange.ForkBefore, RowChange.Revert), idle.rowChanges(first))
        assertEquals(listOf(RowChange.Fork, RowChange.Revert), idle.rowChanges(reply))
        assertEquals(listOf(RowChange.Undo, RowChange.Fork, RowChange.Revert), idle.copy(pendingRevert = true).rowChanges(reply))
        val running = idle.copy(running = true, pendingRevert = true)
        assertEquals(listOf(RowChange.ForkBefore), running.rowChanges(prompt))
        assertTrue(running.rowChanges(reply).isEmpty())
        assertTrue(running.copy(stopping = true).rowChanges(prompt).isEmpty())
        assertEquals(listOf(RowChange.ForkBefore), idle.copy(inFlight = "queued").rowChanges(prompt))
        assertTrue(idle.copy(sending = true).rowChanges(prompt).isEmpty())
        assertTrue(idle.copy(phase = Phase.Offline("Gone")).rowChanges(prompt).isEmpty())
        assertTrue(idle.copy(features = emptyList()).rowChanges(prompt).isEmpty())
        val older = idle.copy(features = listOf(FORK_FEATURE, REVERT_FEATURE))
        assertEquals(listOf(RowChange.ForkBefore), older.rowChanges(prompt))
        assertTrue(older.rowChanges(reply).isEmpty())
    }

    @Test fun aReturnedPromptBecomesTheDraftItWas() {
        val pdf = Attachment("a", "plan.pdf", PDF_TYPE, Base64.encode("%PDF-1.7".encodeToByteArray()), 8)
        val image = Base64.encode(byteArrayOf(0x89.toByte()) + "PNG\r\n\u001a\n".encodeToByteArray())
        val blocks = JSONArray().put(JSONObject().put("type", "text").put("text", "Compare"))
            .put(JSONObject("""{"type":"resource_link","name":"src/main.rs","uri":"file:///src/main.rs"}"""))
            .put(JSONObject().put("type", "text").put("text", "with this\n--- attachment:x/my%20notes.txt ---\none\n--- attachment:y/b.txt ---\ntwo"))
            .put(JSONObject().put("type", "image").put("mimeType", "image/png").put("data", image)).put(pdf.block())
        val (draft, complete) = promptDraft(blocks)
        assertTrue(complete)
        assertEquals("Compare\n@src/main.rs\nwith this", draft.text)
        assertEquals(listOf("my notes.txt" to "one", "b.txt" to "two", "Image" to image, "plan.pdf" to pdf.data), draft.files.map { it.name to it.data })
        val (text, file) = promptDraft(JSONArray().put(JSONObject().put("type", "text").put("text", "Read\n--- attachment:z/notes.txt ---\nabove"))
            .put(JSONObject("""{"type":"resource_link","name":"my notes.md","uri":"file:///my%20notes.md"}""")).put(JSONObject("""{"type":"text","text":"below"}"""))).first
        assertEquals("Read" to "above\n@\"my notes.md\"\nbelow", text to file.single().data)
        val (kept, whole) = promptDraft(JSONArray().put(JSONObject("""{"type":"text","text":"Look"}""")).put(JSONObject("""{"type":"image","data":"%%"}""")))
        assertEquals(Draft("Look"), kept)
        assertFalse(whole)
    }
}
