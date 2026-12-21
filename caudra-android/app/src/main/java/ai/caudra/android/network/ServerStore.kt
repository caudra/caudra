package ai.caudra.android.network

import ai.caudra.android.notifications.TrackerApplication
import ai.caudra.push.AnswerKeys
import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyInfo
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.SecretKeyFactory
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.json.JSONArray

private const val PROVIDER = "AndroidKeyStore"
private const val CIPHER = "AES/GCM/NoPadding"
private const val IV_BYTES = 12
private const val TAG_BITS = 128
private const val KEY_BYTES = 32
private const val WRAPPED_BYTES = IV_BYTES + KEY_BYTES + TAG_BITS / 8
private const val PAIRINGS = "pairings.v1"
private const val AUTH_KEY = "caudra.pairings.auth.v1"
private val protectedHeader = "Caudra lock v1\n".toByteArray()

internal val Context.vault get() = (applicationContext as TrackerApplication).vault

internal interface ServerStore {
    fun read(): List<Credentials>
    fun write(records: List<Credentials>)
}

internal enum class LockDelay(val minutes: Int, val label: String) {
    Immediate(0, "Immediately"), Minute(1, "1 minute"), Five(5, "5 minutes"), Fifteen(15, "15 minutes"),
    Hour(60, "1 hour"), Day(24 * 60, "24 hours"),
}

internal data class Access(val enabled: Boolean, val locked: Boolean, val delay: LockDelay = LockDelay.Five)

internal enum class LockAction { Enable, Unlock, Disable }

internal class PairingVault(private val app: Context) : ServerStore {
    private val file = EncryptedFile(app, PAIRINGS)
    private val mutable = MutableStateFlow(runCatching { file.hasLock() }.getOrDefault(true).let { Access(it, it) })
    val access = mutable.asStateFlow()
    val enabled get() = access.value.enabled
    private var records: List<Credentials>? = null
    private var secret: ByteArray? = null
    private var wrapped: ByteArray? = null
    private var pending: Pair<LockAction, Cipher>? = null

    @Synchronized override fun read(): List<Credentials> {
        if (access.value.locked) throw IOException("Caudra is locked.")
        return records ?: file.read().credentials().also { records = it }
    }

    private fun JSONArray.credentials() = List(length()) { Credentials.decode(getJSONObject(it)) }

    @Synchronized override fun write(records: List<Credentials>) {
        check(!access.value.locked)
        val data = JSONArray(records.map { it.encode() })
        if (enabled) save(data, access.value.delay, requireNotNull(secret), requireNotNull(wrapped)) else file.write(data)
        this.records = records
    }

    private fun save(data: JSONArray, delay: LockDelay, key: ByteArray, envelope: ByteArray) {
        val payload = JSONArray().put(delay.minutes).put(data)
        file.replace(protectedHeader + envelope + encrypt(SecretKeySpec(key, "AES"), payload))
    }

    @Synchronized fun changeDelay(delay: LockDelay) {
        val data = JSONArray(read().map { it.encode() })
        save(data, delay, requireNotNull(secret), requireNotNull(wrapped))
        mutable.value = access.value.copy(delay = delay)
    }

    @Synchronized fun cancelChallenge() {
        pending = null
    }

    @Synchronized fun lock() {
        if (!enabled) return
        pending = null
        records = null
        secret?.fill(0)
        secret = null
        wrapped = null
        mutable.value = Access(true, true)
    }

    @Synchronized fun challenge(action: LockAction): Cipher {
        check(Build.VERSION.SDK_INT >= Build.VERSION_CODES.R)
        check(action == when {
            !enabled -> LockAction.Enable
            access.value.locked -> LockAction.Unlock
            else -> LockAction.Disable
        })
        val key = androidKey(AUTH_KEY, authenticate = true, create = action == LockAction.Enable)
        val info = SecretKeyFactory.getInstance(key.algorithm, PROVIDER).getKeySpec(key, KeyInfo::class.java) as KeyInfo
        @Suppress("DEPRECATION")
        val hardware = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            info.securityLevel == KeyProperties.SECURITY_LEVEL_TRUSTED_ENVIRONMENT || info.securityLevel == KeyProperties.SECURITY_LEVEL_STRONGBOX
        } else info.isInsideSecureHardware
        if (!hardware || !info.isUserAuthenticationRequired || !info.isUserAuthenticationRequirementEnforcedBySecureHardware ||
            info.userAuthenticationValidityDurationSeconds > 0) {
            throw HardwareUnavailable()
        }
        val cipher = Cipher.getInstance(CIPHER)
        if (action == LockAction.Enable) cipher.init(Cipher.ENCRYPT_MODE, key)
        else cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, file.bytes(), protectedHeader.size, IV_BYTES))
        pending = action to cipher
        return cipher
    }

    @Synchronized fun authenticate(action: LockAction, cipher: Cipher) {
        check(pending?.first == action && pending?.second === cipher)
        pending = null
        if (action == LockAction.Enable) {
            val key = ByteArray(KEY_BYTES).also(SecureRandom()::nextBytes)
            val envelope = cipher.iv + cipher.doFinal(key)
            val data = JSONArray(read().map { it.encode() })
            synchronized(AnswerKeys) {
                AnswerKeys.erase(app)
                save(data, LockDelay.Five, key, envelope)
                secret = key
                wrapped = envelope
                mutable.value = Access(true, false)
            }
            file.retireKey()
            return
        }
        val bytes = file.bytes()
        val from = protectedHeader.size
        val envelope = bytes.copyOfRange(from, from + WRAPPED_BYTES)
        val key = cipher.doFinal(envelope, IV_BYTES, WRAPPED_BYTES - IV_BYTES)
        val payload = decrypt(SecretKeySpec(key, "AES"), bytes, from + WRAPPED_BYTES)
        val data = payload.getJSONArray(1)
        val decoded = data.credentials()
        val delay = LockDelay.entries.first { it.minutes == payload.getInt(0) }
        if (action == LockAction.Disable) {
            file.write(data)
            key.fill(0)
            secret?.fill(0)
            secret = null
            wrapped = null
            mutable.value = Access(false, false)
            KeyStore.getInstance(PROVIDER).apply { load(null); deleteEntry(AUTH_KEY) }
        } else {
            secret = key
            wrapped = envelope
            records = decoded
            mutable.value = Access(true, false, delay)
        }
    }
}

internal class HardwareUnavailable : Exception()

private fun androidKey(alias: String, authenticate: Boolean = false, create: Boolean = true): SecretKey {
    val store = KeyStore.getInstance(PROVIDER).apply { load(null) }
    if (!authenticate || !create) (store.getKey(alias, null) as? SecretKey)?.let { return it }
    if (!create) throw KeyPermanentlyInvalidatedException()
    val builder = KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
        .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
        .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
        .setKeySize(KEY_BYTES * 8)
    if (authenticate) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) throw HardwareUnavailable()
        builder.setUserAuthenticationRequired(true).setUserAuthenticationParameters(0,
            KeyProperties.AUTH_BIOMETRIC_STRONG or KeyProperties.AUTH_DEVICE_CREDENTIAL)
    }
    return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER).run {
        init(builder.build())
        generateKey()
    }
}

private fun encrypt(key: SecretKey, data: JSONArray): ByteArray {
    val cipher = Cipher.getInstance(CIPHER)
    cipher.init(Cipher.ENCRYPT_MODE, key)
    return cipher.iv + cipher.doFinal(data.toString().toByteArray())
}

private fun decrypt(key: SecretKey, bytes: ByteArray, offset: Int = 0): JSONArray {
    val cipher = Cipher.getInstance(CIPHER)
    cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, bytes, offset, IV_BYTES))
    val start = offset + IV_BYTES
    return JSONArray(cipher.doFinal(bytes, start, bytes.size - start).decodeToString())
}

internal class EncryptedFile(context: Context, name: String) {
    private val file = AtomicFile(File(context.noBackupFilesDir, name))
    private val alias = "caudra.$name"

    fun retireKey() {
        KeyStore.getInstance(PROVIDER).apply { load(null); deleteEntry(alias) }
    }

    fun hasLock(): Boolean = try {
        file.openRead().use { input -> protectedHeader.all { input.read() == it.toInt() } }
    } catch (_: FileNotFoundException) {
        false
    }

    fun bytes(): ByteArray = file.readFully()

    fun read(): JSONArray {
        val bytes = try {
            file.readFully()
        } catch (_: FileNotFoundException) {
            return JSONArray()
        }
        return decrypt(androidKey(alias, create = false), bytes)
    }

    fun write(records: JSONArray) {
        if (records.length() == 0) return file.delete()
        replace(encrypt(androidKey(alias), records))
    }

    fun replace(bytes: ByteArray) {
        val output = file.startWrite()
        try {
            output.write(bytes)
            file.finishWrite(output)
        } catch (error: Exception) {
            file.failWrite(output)
            throw error
        }
        check(file.readFully().contentEquals(bytes))
    }
}
