package ai.caudra.android.share

import ai.caudra.android.HubState
import ai.caudra.android.chat.ATTACHMENTS_TOO_LARGE
import ai.caudra.android.chat.AttachmentException
import ai.caudra.android.chat.Draft
import ai.caudra.android.chat.readAttachment
import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import ai.caudra.android.recentShortcuts
import ai.caudra.android.workspace.Place
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

class SharesTest {
    @Test fun mergesWithoutReplacingTheOriginalDraft() {
        val file = readAttachment("a.txt", "example".byteInputStream())
        val original = Draft("existing", listOf(file))
        assertEquals(Draft("existing\n\ncaption", listOf(file, file)), mergeShare(original, Draft("caption", listOf(file))))
        assertThrows(AttachmentException::class.java) { mergeShare(original, Draft(files = List(8) { file })) }
        assertEquals(listOf(file), original.files)
    }

    @Test fun directShareOpensOnlyAListedChatOnTheActiveComputer() {
        val row = Session("1", "self", "A", "", "", "idle", 3L)
        val state = HubState(active = Server("desk", "Desk"), sessions = listOf(row))
        val target = state.recentShortcuts().single().id
        val ready = ShareState.Ready(SharedBatch("note", emptyList()), Draft("note"), null, target)
        assertNull(state.directShare(ready.copy(target = null)))
        assertEquals(DirectShare.Chat(row), state.directShare(ready))
        assertEquals(DirectShare.Waiting, state.copy(sessions = null).directShare(ready))
        assertEquals(DirectShare.Unavailable, state.copy(sessions = null, offline = true).directShare(ready))
        assertEquals(DirectShare.Unavailable, state.copy(active = Server("other", "Desk")).directShare(ready))
        assertEquals(DirectShare.Unavailable, state.copy(sessions = emptyList()).directShare(ready))
        assertEquals(DirectShare.Unavailable, state.directShare(ready.copy(draft = null, reason = ATTACHMENTS_TOO_LARGE)))
    }

    @Test fun keepsNamesInTheChosenFolder() {
        assertEquals(listOf("folder/a b"), uploadPaths("folder", listOf("a b")))
        for (names in listOf(listOf("../a"), listOf("b/c"), listOf(".git"), listOf("A", "a"))) {
            assertThrows(IllegalArgumentException::class.java) { uploadPaths("folder", names) }
        }
    }

    @Test fun preflightRejectsAnExistingOrBlockedDestination() {
        assertNull(uploadConflict("""{"existing":[],"blocked":[]}"""))
        assertNotNull(uploadConflict("""{"existing":["a"],"blocked":[]}"""))
        assertNotNull(uploadConflict("""{"existing":[],"blocked":[{"path":"b"}]}"""))
    }

    @Test fun partialUploadsOnlyReferenceConfirmedPaths() {
        val result = ShareState.Uploading(Server("id", "local"), Place("project", "/repo", "id"),
            listOf("folder/a", "folder/b"), "caption", 1, "interrupted")
        assertEquals(Draft("caption\n\nfolder/a"), result.references())
    }
}
