package ai.caudra.intents

import java.io.File
import java.nio.file.Files
import org.junit.After
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

private const val FILE_NAME = "0-photo.jpg"

class SharedFilesTest {
  private val root: File = Files.createTempDirectory("shared").toFile()

  @After
  fun removeRoot() {
    root.deleteRecursively()
  }

  private fun share(): File = newShareDirectory(root).also { File(it, FILE_NAME).writeText(FILE_NAME) }

  @Test
  fun a_new_share_leaves_the_files_of_the_one_before() {
    val first = share()
    val second = share()
    assertNotEquals(first, second)
    assertTrue(File(first, FILE_NAME).exists())
  }

  @Test
  fun releasing_a_share_deletes_its_files_only() {
    val kept = share()
    val released = share()
    assertTrue(releaseShare(root, released.name))
    assertFalse(released.exists())
    assertTrue(File(kept, FILE_NAME).exists())
  }

  @Test
  fun release_refuses_a_name_outside_the_shares() {
    val outside = File(root.parentFile, "${root.name}-outside").apply { mkdirs() }
    assertFalse(releaseShare(root, "../${outside.name}"))
    assertFalse(releaseShare(root, ".."))
    assertTrue(outside.exists())
    outside.deleteRecursively()
  }
}
