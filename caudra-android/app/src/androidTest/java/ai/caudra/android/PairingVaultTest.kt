package ai.caudra.android

import ai.caudra.android.network.HardwareUnavailable
import ai.caudra.android.network.LockAction
import ai.caudra.android.network.PairingVault
import ai.caudra.android.network.ServerClient
import android.app.KeyguardManager
import android.content.ContextWrapper
import android.os.Build
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.io.IOException
import java.util.UUID
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test

class PairingVaultTest {
    private val app = InstrumentationRegistry.getInstrumentation().targetContext

    @Test fun truncatedProtectedFileNeverOpensAsAnEmptyPairingList() {
        val directory = File(app.cacheDir, UUID.randomUUID().toString())
        val context = object : ContextWrapper(app) {
            override fun getNoBackupFilesDir() = directory
        }
        directory.mkdir()
        try {
            val file = File(directory, "pairings.v1")
            val truncated = "Caudra lock v1\n".toByteArray()
            file.writeBytes(truncated)
            val vault = PairingVault(context)
            assertTrue(vault.access.value.locked)
            assertThrows(IOException::class.java) { ServerClient(vault).servers() }
            assertThrows(IllegalStateException::class.java) { vault.write(emptyList()) }
            assertThrows(IllegalStateException::class.java) { vault.challenge(LockAction.Disable) }
            assertArrayEquals(truncated, file.readBytes())
        } finally {
            directory.deleteRecursively()
        }
    }

    @Test fun creatingAPromptDoesNotAuthorizeEncryption() {
        assumeTrue(Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && app.getSystemService(KeyguardManager::class.java).isDeviceSecure)
        val vault = PairingVault(app)
        assumeTrue(!vault.enabled)
        try {
            val cipher = vault.challenge(LockAction.Enable)
            assertThrows(Exception::class.java) { cipher.doFinal(ByteArray(32)) }
            vault.cancelChallenge()
            assertThrows(IllegalStateException::class.java) { vault.authenticate(LockAction.Enable, cipher) }
        } catch (_: HardwareUnavailable) {
            assertFalse(vault.enabled)
        }
    }
}
