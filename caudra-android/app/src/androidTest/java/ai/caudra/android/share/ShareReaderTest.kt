package ai.caudra.android.share

import android.content.ClipData
import android.content.ContentProvider
import android.content.ContentResolver
import android.content.ContentValues
import android.content.ContextWrapper
import android.content.Intent
import android.content.pm.PackageManager
import android.database.MatrixCursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import android.provider.Settings
import android.system.Os
import androidx.test.filters.SdkSuppress
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.io.FileNotFoundException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

@SdkSuppress(minSdkVersion = 29)
class ShareReaderTest {
    private val app = InstrumentationRegistry.getInstrumentation().targetContext
    @get:Rule val folder = TemporaryFolder(app.cacheDir)
    private val cache by lazy { folder.newFolder() }
    private val data = byteArrayOf(0, -1, 23, 0, 9)
    private val first = Uri.parse("content://${Settings.AUTHORITY}/first")
    private val second = Uri.parse("content://${Settings.AUTHORITY}/second")
    private var allowed = true
    private var owner = app.packageName
    private var opened = 0
    private var onOpen: () -> Unit = {}
    private val resolver = ContentResolver.wrap(object : ContentProvider() {
        override fun onCreate() = true
        override fun getType(uri: Uri) = "text/plain\r\nsecret"
        override fun query(uri: Uri, projection: Array<out String>?, selection: String?, args: Array<out String>?, order: String?) =
            MatrixCursor(arrayOf(OpenableColumns.SIZE, OpenableColumns.DISPLAY_NAME)).apply { addRow(arrayOf<Any>(0, "data.bin")) }

        override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
            opened++
            onOpen()
            val source = folder.newFile().apply { writeBytes(data) }
            return ParcelFileDescriptor.open(source, ParcelFileDescriptor.MODE_READ_ONLY)
        }

        override fun insert(uri: Uri, values: ContentValues?) = error("Unexpected insert")
        override fun delete(uri: Uri, selection: String?, args: Array<out String>?) = error("Unexpected delete")
        override fun update(uri: Uri, values: ContentValues?, selection: String?, args: Array<out String>?) = error("Unexpected update")
    })
    private val reader = ShareReader(object : ContextWrapper(app) {
        override fun getCacheDir(): File = cache
        override fun getContentResolver(): ContentResolver = resolver
        override fun getPackageName() = owner
        override fun checkUriPermission(uri: Uri, pid: Int, uid: Int, modeFlags: Int): Int =
            if (allowed && modeFlags == Intent.FLAG_GRANT_READ_URI_PERMISSION) PackageManager.PERMISSION_GRANTED
            else PackageManager.PERMISSION_DENIED
    })

    private fun send(uri: Uri) = Intent(Intent.ACTION_SEND).apply {
        flags = Intent.FLAG_GRANT_READ_URI_PERMISSION
        putExtra(Intent.EXTRA_STREAM, uri)
    }

    private fun multiple() = Intent(Intent.ACTION_SEND_MULTIPLE).apply {
        flags = Intent.FLAG_GRANT_READ_URI_PERMISSION
        putParcelableArrayListExtra(Intent.EXTRA_STREAM, arrayListOf(first, second))
    }

    private suspend fun refused(intent: Intent) {
        try {
            reader.read(intent).use { error("Unexpected share") }
        } catch (error: ShareError) {
            assertFalse(error.message.contains("secret"))
        }
        assertTrue(cache.listFiles()!!.isEmpty())
    }

    @Test fun combinesTextAndClipItemsWithoutRepeatingTheSubjectOrMirroredExtras() = runBlocking {
        val intent = Intent(Intent.ACTION_SEND_MULTIPLE).apply {
            putExtra(Intent.EXTRA_SUBJECT, "title")
            putCharSequenceArrayListExtra(Intent.EXTRA_TEXT, arrayListOf("title", "one"))
            clipData = ClipData.newPlainText(null, "one").apply { addItem(ClipData.Item("two")) }
        }
        reader.read(intent).use {
            assertEquals("title\none\ntwo", it.text)
            assertTrue(it.files.isEmpty())
        }
        refused(Intent(Intent.ACTION_VIEW).putExtra(Intent.EXTRA_TEXT, "hello"))
        refused(Intent(Intent.ACTION_SEND).putExtra(Intent.EXTRA_TEXT, "é".repeat(262_145)))
    }

    @Suppress("DEPRECATION")
    @Test fun rejectsLocalUrisPrivateProvidersAndMissingGrantsBeforeOpeningAnything() = runBlocking {
        refused(send(Uri.fromFile(folder.newFile())))
        refused(send(first).setFlags(0))
        allowed = false
        refused(send(first))
        allowed = true
        refused(multiple().putParcelableArrayListExtra(Intent.EXTRA_STREAM, ArrayList(List(33) { first })))
        owner = app.packageManager.resolveContentProvider(Settings.AUTHORITY, 0)!!.packageName
        refused(send(first))
        assertEquals(0, opened)
    }

    @Test fun stagesActualBytesOnceAndNeverFollowsCacheSymlinks() = runBlocking {
        val outside = folder.newFile().apply { writeBytes(data) }
        val stale = File(cache, "caudra-share-obsolete")
        Os.symlink(outside.path, stale.path)
        val intent = send(first).apply {
            clipData = ClipData.newRawUri(null, first).apply { addItem(ClipData.Item(second)) }
        }
        reader.read(intent).use { batch ->
            reader.cleanup()
            assertFalse(stale.exists())
            assertArrayEquals(data, outside.readBytes())
            assertEquals(listOf("data.bin", "data (2).bin"), batch.files.map { it.name })
            assertEquals(2, opened)
            batch.files.forEach {
                assertEquals("application/octet-stream", it.mime)
                assertEquals(data.size.toLong(), it.size)
                assertArrayEquals(data, it.file.readBytes())
            }
        }
        assertTrue(cache.listFiles()!!.isEmpty())
    }

    @Test fun rollsBackTheWholeBatchOnReadFailureOrCancellation() = runBlocking {
        onOpen = { if (opened == 2) throw FileNotFoundException("secret") }
        refused(multiple())
        assertEquals(2, opened)
        val job = launch(start = CoroutineStart.LAZY) { reader.read(multiple()).close() }
        onOpen = { if (opened == 4) job.cancel() }
        job.start()
        job.join()
        assertTrue(job.isCancelled)
        assertTrue(cache.listFiles()!!.isEmpty())
    }
}
