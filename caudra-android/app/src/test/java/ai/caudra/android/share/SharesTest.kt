package ai.caudra.android.share

import ai.caudra.android.chat.AttachmentException
import ai.caudra.android.chat.Draft
import ai.caudra.android.chat.readAttachment
import ai.caudra.android.network.Server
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
