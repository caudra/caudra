package ai.caudra.android

import ai.caudra.android.network.Access
import ai.caudra.android.network.HardwareUnavailable
import ai.caudra.android.network.LockAction
import ai.caudra.android.network.LockDelay
import ai.caudra.android.network.PairingVault
import ai.caudra.android.network.vault
import ai.caudra.android.notifications.Preference
import ai.caudra.android.notifications.TrackerApplication
import android.app.Application
import android.content.ActivityNotFoundException
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.view.WindowManager.LayoutParams.FLAG_SECURE
import androidx.activity.compose.LocalActivity
import androidx.activity.viewModels
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG
import androidx.biometric.BiometricManager.Authenticators.DEVICE_CREDENTIAL
import androidx.biometric.BiometricPrompt
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.text.contextmenu.data.TextContextMenuItem
import androidx.compose.foundation.text.contextmenu.modifier.filterTextContextMenuComponents
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import androidx.fragment.app.FragmentActivity
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.withResumed
import java.util.concurrent.TimeUnit
import javax.crypto.Cipher
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

private const val AUTHENTICATORS = BIOMETRIC_STRONG or DEVICE_CREDENTIAL
private const val UNLOCK = "Unlock Caudra"
private const val INVALID_KEY = "Android can no longer unlock these connections. Clear Caudra’s storage in Android settings and pair again. This removes local drafts and settings."

internal class LockTimer(private val lock: () -> Unit) {
    private var visible = 0
    private var deadline: Long? = null

    fun start(now: Long) {
        expire(now)
        visible++
        deadline = null
    }

    fun stop(now: Long, delay: LockDelay?): Long? {
        visible--
        if (visible != 0 || delay == null) return null
        val duration = TimeUnit.MINUTES.toMillis(delay.minutes.toLong())
        deadline = now + duration
        expire(now)
        return duration.takeIf { it > 0 }
    }

    fun expire(now: Long) {
        if (now < (deadline ?: return)) return
        deadline = null
        lock()
    }
}

internal class LockLifecycle(private val vault: PairingVault) {
    private val timer = LockTimer(vault::lock)
    private val handler = Handler(Looper.getMainLooper())
    private val expire = Runnable { timer.expire(SystemClock.elapsedRealtime()) }

    fun start() {
        handler.removeCallbacks(expire)
        timer.start(SystemClock.elapsedRealtime())
    }

    fun stop(rotating: Boolean) {
        val access = vault.access.value
        val delay = access.delay.takeIf { !rotating && access.enabled && !access.locked }
        timer.stop(SystemClock.elapsedRealtime(), delay)?.let { handler.postDelayed(expire, it) }
    }
}

internal class LockPrompt(app: Application) : AndroidViewModel(app) {
    private val vault = app.vault
    var busy by mutableStateOf(false)
        private set
    var error by mutableStateOf<String?>(null)
        private set
    private var action: LockAction? = null
    var automatic = true

    fun finish(message: String? = null) {
        action = null
        busy = false
        error = message
    }

    fun prepare(request: LockAction, show: (Cipher) -> Unit) {
        if (busy) return
        busy = true
        error = null
        action = request
        viewModelScope.launch {
            try {
                val cipher = withContext(Dispatchers.IO) { vault.challenge(request) }
                show(cipher)
            } catch (e: CancellationException) {
                throw e
            } catch (_: HardwareUnavailable) {
                finish("This phone can’t protect the unlock key in secure hardware.")
            } catch (_: KeyPermanentlyInvalidatedException) {
                finish(INVALID_KEY)
            } catch (_: Exception) {
                finish(if (vault.enabled) "Couldn’t open the unlock key. Check your screen lock and try again." else "Couldn’t set up app lock. Check your screen lock and try again.")
            }
        }
    }

    fun authenticated(cipher: Cipher?) {
        val request = action ?: return
        action = null
        if (cipher == null) return finish("Android didn’t unlock the key. Try again.")
        change { vault.authenticate(request, cipher) }
    }

    fun delay(value: LockDelay) = change { vault.changeDelay(value) }

    private fun change(work: () -> Unit) {
        busy = true
        viewModelScope.launch {
            try {
                withContext(Dispatchers.IO) { work() }
                finish()
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                finish(if (vault.access.value.locked) "Couldn’t unlock the saved connections. Try again." else "Couldn’t update app lock. Try again.")
            }
        }
    }
}

abstract class GuardedActivity : FragmentActivity() {
    internal val prompt by viewModels<LockPrompt>()
    private lateinit var biometric: BiometricPrompt
    private val app get() = application as TrackerApplication
    private val secure get() = app.phone.value.screenSecurity
    private var showingLock = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (secure) window.addFlags(FLAG_SECURE)
        window.decorView.viewTreeObserver.addOnPreDrawListener { !vault.access.value.locked || showingLock }
        biometric = BiometricPrompt(this, object : BiometricPrompt.AuthenticationCallback() {
            override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                if (lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) prompt.authenticated(result.cryptoObject?.cipher)
                else prompt.finish()
            }
            override fun onAuthenticationError(code: Int, message: CharSequence) {
                prompt.finish(if (code == BiometricPrompt.ERROR_USER_CANCELED || code == BiometricPrompt.ERROR_CANCELED) null else message.toString())
            }
        })
    }

    override fun onStart() {
        app.protection.start()
        if (secure) window.addFlags(FLAG_SECURE)
        super.onStart()
    }

    override fun onStop() {
        if (!isChangingConfigurations && prompt.busy) {
            biometric.cancelAuthentication()
            vault.cancelChallenge()
        }
        app.protection.stop(isChangingConfigurations)
        super.onStop()
    }

    internal fun authenticate(action: LockAction) {
        val title = when (action) {
            LockAction.Enable -> "Turn on app lock"
            LockAction.Disable -> "Turn off app lock"
            LockAction.Unlock -> UNLOCK
        }
        prompt.prepare(action) { cipher ->
            if (!lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)) prompt.finish()
            else biometric.authenticate(BiometricPrompt.PromptInfo.Builder().setTitle(title)
                .setAllowedAuthenticators(AUTHENTICATORS).build(), BiometricPrompt.CryptoObject(cipher))
        }
    }

    internal fun lockNow() {
        prompt.automatic = false
        vault.lock()
    }

    @Composable
    protected fun GuardedContent(content: @Composable () -> Unit) {
        val access by vault.access.collectAsState()
        val holder = rememberSaveableStateHolder()
        SideEffect { showingLock = access.locked }
        if (LocalPhone.current.screenSecurity) DisposableEffect(window) {
            window.addFlags(FLAG_SECURE)
            onDispose { if (!secure) window.clearFlags(FLAG_SECURE) }
        }
        AppTheme(window) {
            if (access.locked) {
                LaunchedEffect(Unit) {
                    lifecycle.withResumed { if (prompt.automatic) authenticate(LockAction.Unlock) }
                    prompt.automatic = false
                }
                Surface(Modifier.fillMaxSize()) {
                    Box(Modifier.safeDrawingPadding(), contentAlignment = Alignment.Center) {
                        Column(Modifier.widthIn(max = 400.dp).verticalScroll(rememberScrollState()).padding(28.dp),
                            horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(16.dp)) {
                            Icon(Icons.Rounded.Lock, null, Modifier.size(44.dp), tint = MaterialTheme.colorScheme.primary)
                            Text("Caudra is locked", style = MaterialTheme.typography.headlineSmall)
                            prompt.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                            Button({ authenticate(LockAction.Unlock) }, enabled = !prompt.busy) { Text(UNLOCK) }
                        }
                    }
                }
            } else {
                SideEffect { prompt.automatic = true }
                val ask = stringResource(R.string.widget_ask)
                holder.SaveableStateProvider("unlocked") {
                    Box(Modifier.filterTextContextMenuComponents { (it as? TextContextMenuItem)?.label != ask }, propagateMinConstraints = true) { content() }
                }
            }
        }
    }
}

@Composable
internal fun LockSettings(access: Access) {
    val activity = LocalActivity.current as? GuardedActivity ?: return
    val prompt = activity.prompt
    var available by remember { mutableStateOf(false) }
    LifecycleResumeEffect(Unit) {
        available = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
            BiometricManager.from(activity).canAuthenticate(AUTHENTICATORS) == BiometricManager.BIOMETRIC_SUCCESS
        onPauseOrDispose { }
    }
    Preference("Require unlock", access.enabled, !prompt.busy && (access.enabled || available)) {
        activity.authenticate(if (it) LockAction.Enable else LockAction.Disable)
    }
    val explanation = when {
        Build.VERSION.SDK_INT < Build.VERSION_CODES.R -> "App lock requires Android 11 or later."
        !available -> "Set a PIN, pattern or password in Android settings to use app lock."
        else -> "Require a strong biometric or your phone’s screen lock to access your hubs and linked nodes, including agents and terminals. Android protects the key in secure hardware."
    }
    Text(explanation, style = MaterialTheme.typography.bodyMedium)
    prompt.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
    if (!available && !access.enabled) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) TextButton({
            try {
                activity.startActivity(Intent(Settings.ACTION_SECURITY_SETTINGS))
            } catch (_: ActivityNotFoundException) {
                activity.startActivity(Intent(Settings.ACTION_SETTINGS))
            }
        }) { Text("Open Android security settings") }
        return
    }
    Text("With app lock on, open Caudra to answer requests. To block screenshots or hide notification details, go to Privacy.",
        style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    if (!access.enabled) {
        Text("Removing your phone’s screen lock can make saved connections unusable. You’ll need to pair again.",
            style = MaterialTheme.typography.bodyMedium)
        return
    }
    Text("Lock after leaving Caudra", style = MaterialTheme.typography.titleMedium)
    Column(Modifier.selectableGroup()) {
        for (delay in LockDelay.entries) {
            val selected = access.delay == delay
            Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).selectable(selected, !prompt.busy, Role.RadioButton, onClick = {
                if (!selected) prompt.delay(delay)
            }), verticalAlignment = Alignment.CenterVertically) {
                RadioButton(selected, onClick = null)
                Text(delay.label, Modifier.padding(start = 16.dp))
            }
        }
    }
    Text("If Android closes Caudra, you’ll need to unlock it again.", style = MaterialTheme.typography.bodyMedium)
    TextButton(activity::lockNow, enabled = !prompt.busy) { ActionLabel(Icons.Rounded.Lock, "Lock now") }
}
