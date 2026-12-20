package ai.caudra.android.share

import java.io.ByteArrayOutputStream
import java.io.InputStream
import kotlinx.coroutines.CancellationException
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class SharedFilesTest {
    @get:Rule val folder = TemporaryFolder()

    @Test fun refusesPathsReservedNamesAndHiddenCharacters() {
        listOf(
            "", " ", ".", "..", "../private", "one/two", "a\\b", "C:file", "file:stream", "name.", "name ",
            ".GiT", ".git.", "git~1", ".caudra-tmp-upload", "CON.txt", "lpt1", "a\u0000b", "a\u009fb", "\ud800",
            "a\nb", "a\u202eb", "a\u2028b", "a\u200bb", "a\uff0fb", "é".repeat(128),
        ).forEach { assertFalse(it, safeFileName(it)) }
        listOf(".gitignore", "notes 1.2.md", "写真.png", "a".repeat(255)).forEach { assertTrue(it, safeFileName(it)) }
    }

    @Test fun givesUnsafeOrDuplicateNamesDistinctSafeDefaults() {
        val files = mutableListOf<SharedFile>()
        fun add(name: String?): String = uniqueName(name, files).also {
            files += SharedFile(it, "application/octet-stream", folder.newFile())
        }
        assertEquals("Shared file", add(null))
        assertEquals("Shared file (2)", add("../secret"))
        assertEquals("Test.zip", add("Test.zip"))
        assertEquals("test (2).zip", add("test.zip"))
        assertEquals("test (3).zip", add("test.zip"))
        val long = "a".repeat(255)
        add(long)
        assertTrue(safeFileName(add(long)))
        assertEquals(files.size, files.map { it.name.lowercase() }.distinct().size)
    }

    @Test fun acceptsBinaryAtTheLimitAndReadsOnlyOneExtraByte() {
        val data = ByteArray(100_000) { it.toByte() }
        val output = ByteArrayOutputStream()
        assertEquals(data.size.toLong(), copyBounded(data.inputStream(), output, data.size.toLong()) {})
        assertArrayEquals(data, output.toByteArray())
        assertEquals(0L, copyBounded(byteArrayOf().inputStream(), output, 0) {})
        val source = data.inputStream()
        output.reset()
        assertThrows(ShareError::class.java) { copyBounded(source, output, 10) {} }
        assertEquals(data.size - 11, source.available())
        assertEquals(0, output.size())
    }

    @Test fun stopsWhenCancelledOrWhenTheSourceMakesNoProgress() {
        val stalled = object : InputStream() {
            override fun read(): Int = error("Unexpected single byte read")
            override fun read(buffer: ByteArray, offset: Int, length: Int): Int = 0
        }
        val output = ByteArrayOutputStream()
        assertThrows(ShareError::class.java) { copyBounded(stalled, output, 1) {} }
        val data = ByteArray(100_000)
        assertThrows(CancellationException::class.java) {
            copyBounded(data.inputStream(), output, data.size.toLong()) {
                if (output.size() > 0) throw CancellationException()
            }
        }
        assertTrue(output.size() in 1 until data.size)
    }

    @Test fun closingTwiceRemovesOnlyTheStagedFiles() {
        val untouched = folder.newFile()
        val files = List(2) { SharedFile("file$it", "application/octet-stream", folder.newFile()) }
        val batch = SharedBatch("", files)
        batch.close()
        batch.close()
        assertTrue(untouched.exists())
        assertTrue(files.none { it.file.exists() })
    }
}
