package ai.caudra.android.chat

import java.io.File
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class OutboxTest {
    @get:Rule val folder = TemporaryFolder()
    private val prompt = PendingPrompt("self", "session", "Title", MessageIds.next(), "prompt", "Line one\nLine two")

    @Test fun anUpgradeKeepsTextOnlyRowsButNeverDropsMalformedFiles() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        val file = File(folder.root, "outbox-one.json")
        val old = prompt.encode().apply { remove("files") }
        file.writeText("[$old]")
        assertEquals(listOf(prompt), Outbox(folder.root, "one", io).load())
        old.put("files", "not an array")
        file.writeText("[$old]")
        assertTrue(runCatching { Outbox(folder.root, "one", io).load() }.isFailure)
        assertEquals("[$old]", file.readText())
    }

    @Test fun forgettingErasesOnlyTheRightComputerAndFencesLateWrites() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        val first = Outbox(folder.root, "one", io)
        val second = Outbox(folder.root, "two", io)
        first.add(prompt)
        second.add(prompt)
        first.forget()
        assertTrue(runCatching { first.add(prompt) }.isFailure)
        assertTrue(Outbox(folder.root, "one", io).load().isEmpty())
        assertEquals(listOf(prompt), Outbox(folder.root, "two", io).load())
        assertFalse(File(folder.root, "outbox-one.json").exists())
    }

    @Test fun failedOrStaleWritesCannotReplaceTheLastCommittedQueue() = runTest {
        val io = StandardTestDispatcher(testScheduler)
        val queue = Outbox(folder.root, "one", io)
        queue.add(prompt)
        val attempt = prompt.copy(delivery = Delivery.Uncertain)
        queue.replace(prompt, attempt)
        assertTrue(runCatching { queue.replace(prompt, null) }.isFailure)
        val blocked = File(folder.root, "outbox-one.json.partial")
        assertTrue(blocked.mkdir())
        assertTrue(runCatching { queue.replace(attempt, null) }.isFailure)
        assertEquals(listOf(attempt), queue.entries.value)
        assertEquals(listOf(attempt), Outbox(folder.root, "one", io).load())
    }
}
