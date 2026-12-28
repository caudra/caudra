package ai.caudra.android.chat

import ai.caudra.android.network.Session
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val CHAT = "self/session"
private const val SECRET = "what the tool returned"

class RecentChatsTest {
    private val disk = MemoryRows()
    private var saves = true

    private fun TestScope.opened() = RecentChats(disk, { saves }, StandardTestDispatcher(testScheduler))

    private fun said(index: Int, text: String = "Reply $index") = Message("agent:$index", Role.Agent, text)

    @Test fun aChatReadsTheSameAfterARestartWithoutWhatItsToolsReturned() = runTest {
        val stored = ToolImage.Stored("a".repeat(64), 12)
        val sent = SentContent("Look", listOf(SentFile(FileKind.Image, "a.png", stored), SentFile(FileKind.Pdf, "b.pdf", pages = 3)), more = true)
        val changes = ToolBody.Changes(listOf(FileChange("src/main.rs", 3, 1, listOf(PatchLine(Mark.Added, SECRET)), 0, false)), applied = true, proposed = false)
        val failed = toolBody(JSONObject().put("Shell", JSONObject().put("stdout", SECRET).put("exit_code", 1)))
        val entries = listOf(
            Message("user:1", Role.User, "Look\nImage", sent),
            Notices("notice:1", listOf(SystemNotice("Told", NoticeTone.Warning, observation = true))),
            Compaction("compaction:1", complete = false),
            ToolCall("tool:edit", "src/main.rs", "edit", ToolStatus.Done, tool = "file_edit", body = changes),
            ToolCall("tool:shell", "cargo check", "execute", ToolStatus.Done, SECRET, tool = "shell", script = "cargo check", body = failed),
            said(1),
        )
        opened().keep(CHAT, entries)
        advanceUntilIdle()
        assertFalse(SECRET in disk.text.orEmpty())
        val read = checkNotNull(opened().find(CHAT))
        assertEquals(entries.filterNot { it is ToolCall }, read.filterNot { it is ToolCall })
        val calls = read.filterIsInstance<ToolCall>()
        assertEquals(entries.filterIsInstance<ToolCall>().map { it.summary() }, calls.map { it.summary() })
        assertEquals("Command failed", calls.last().summary().detail)
        assertTrue(calls.none { it.expandable })
    }

    @Test fun bytesOfAnAttachmentAreNotKept() = runTest {
        val image = SentFile(FileKind.Image, "a.png", ToolImage.Inline("data"))
        val chats = opened()
        chats.keep(CHAT, listOf(Message("user:1", Role.User, "", SentContent("", listOf(image), more = false))))
        assertEquals(listOf(image.copy(media = null)), (chats[CHAT]?.single() as Message).sent?.files)
    }

    @Test fun onlyTheEndOfTheLatestChatsIsKept() = runTest {
        val chats = opened()
        repeat(MAX_RECENT + 1) { chat -> chats.keep("self/$chat", List(200) { said(it) }) }
        chats.keep("self/1", listOf(said(0, "x".repeat(100_000)), said(1), said(2)))
        chats.keep("self/new", listOf(said(0)))
        assertNull(chats["self/0"])
        assertNull(chats["self/2"])
        assertEquals("Reply 199", (chats["self/3"]?.last() as Message).text)
        advanceUntilIdle()
        val read = opened()
        assertEquals(listOf(said(1), said(2)), read.find("self/1"))
        assertEquals("Reply 199", (read["self/3"]?.last() as Message).text)
        assertTrue(checkNotNull(read["self/3"]).size < checkNotNull(chats["self/3"]).size)
    }

    @Test fun nothingIsWrittenWhilePreviewsAreOffAndTurningThemOffErasesTheFile() = runTest {
        val chats = opened()
        chats.keep(CHAT, listOf(said(1)))
        advanceUntilIdle()
        saves = false
        chats.save()
        advanceUntilIdle()
        assertTrue(disk.erased)
        assertNull(opened().find(CHAT))
        assertEquals(listOf(said(1)), chats[CHAT])
    }

    @Test fun aChatTheHubNoLongerListsIsDroppedUnlessItsMachineListsNothing() = runTest {
        val chats = opened()
        for (chat in listOf(CHAT, "self/gone", "asleep/session")) chats.keep(chat, listOf(said(1)))
        chats.retain(listOf(Session("session", "self", "", "", "", "idle", 0)))
        advanceUntilIdle()
        assertNull(chats["self/gone"])
        assertFalse("self/gone" in disk.text.orEmpty())
        assertEquals(listOf(said(1)), opened().find(CHAT))
        assertEquals(listOf(said(1)), chats["asleep/session"])
    }

    @Test fun aChatThatWasEmptiedIsDropped() = runTest {
        val chats = opened()
        chats.keep(CHAT, listOf(said(1)))
        chats.keep(CHAT, emptyList())
        advanceUntilIdle()
        assertNull(opened().find(CHAT))
    }

    @Test fun forgettingErasesTheChatsAndIgnoresLateOnes() = runTest {
        val chats = opened()
        chats.keep(CHAT, listOf(said(1)))
        advanceUntilIdle()
        chats.forget()
        chats.keep(CHAT, listOf(said(2)))
        advanceUntilIdle()
        assertNull(disk.text)
    }

    @Test fun aFileThatDoesNotReadIsIgnored() = runTest {
        disk.text = """[{"chat":"$CHAT","rows":[{"key":"agent:1","role":"Oracle","text":""}]}]"""
        assertNull(opened().find(CHAT))
    }
}
