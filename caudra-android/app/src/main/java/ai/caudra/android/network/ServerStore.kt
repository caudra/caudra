package ai.caudra.android.network

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import java.io.File
import java.io.FileNotFoundException
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import org.json.JSONArray

private const val PROVIDER = "AndroidKeyStore"
private const val CIPHER = "AES/GCM/NoPadding"
private const val IV_BYTES = 12
private val pairingsLock = Any()

internal interface ServerStore {
    fun read(): List<Credentials>
    fun write(records: List<Credentials>)
}

internal class EncryptedStore(context: Context) : ServerStore {
    private val file = EncryptedFile(context, "pairings.v1")

    override fun read(): List<Credentials> {
        val array = synchronized(pairingsLock) { file.read() }
        return List(array.length()) { Credentials.decode(array.getJSONObject(it)) }
    }

    override fun write(records: List<Credentials>) = synchronized(pairingsLock) {
        file.write(JSONArray(records.map { it.encode() }))
    }
}

internal class EncryptedFile(context: Context, name: String) {
    private val file = AtomicFile(File(context.noBackupFilesDir, name))
    private val key by lazy {
        val alias = "caudra.$name"
        val store = KeyStore.getInstance(PROVIDER).apply { load(null) }
        store.getKey(alias, null) as? SecretKey ?: KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER).run {
            init(KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256).build())
            generateKey()
        }
    }

    fun read(): JSONArray {
        val bytes = try {
            file.readFully()
        } catch (_: FileNotFoundException) {
            return JSONArray()
        }
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, bytes, 0, IV_BYTES))
        return JSONArray(cipher.doFinal(bytes, IV_BYTES, bytes.size - IV_BYTES).decodeToString())
    }

    fun write(records: JSONArray) {
        if (records.length() == 0) return file.delete()
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.ENCRYPT_MODE, key)
        val ciphertext = cipher.doFinal(records.toString().toByteArray())
        val output = file.startWrite()
        try {
            output.write(cipher.iv)
            output.write(ciphertext)
            file.finishWrite(output)
        } catch (error: Exception) {
            file.failWrite(output)
            throw error
        }
    }
}
