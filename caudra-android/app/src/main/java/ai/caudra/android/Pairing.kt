package ai.caudra.android

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import androidx.compose.ui.platform.LocalContext
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.ContentPaste
import androidx.compose.material.icons.rounded.LaptopMac
import androidx.compose.material.icons.rounded.PhoneAndroid
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp

@Composable
fun Pairing(busy: Boolean, problem: String?, cancel: (() -> Unit)?, pair: (String) -> Unit) {
    var paste by remember { mutableStateOf(false) }
    var scan by remember { mutableStateOf(false) }
    var help by remember { mutableStateOf(false) }
    var cameraError by remember { mutableStateOf(false) }
    var link by remember { mutableStateOf("") }
    val context = LocalContext.current
    var pending by remember { mutableStateOf<String?>(null) }
    var denied by remember { mutableStateOf(false) }
    val localAccess = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { allowed ->
        val value = pending
        pending = null
        denied = !allowed
        if (allowed && value != null) pair(value)
    }
    fun connect(value: String) {
        denied = false
        val url = value.toHttpUrlOrNull()
        if (Build.VERSION.SDK_INT >= 37 && url != null && needsLocalNetwork(url.host) &&
            context.checkSelfPermission(Manifest.permission.ACCESS_LOCAL_NETWORK) != PackageManager.PERMISSION_GRANTED) {
            pending = value
            localAccess.launch(Manifest.permission.ACCESS_LOCAL_NETWORK)
        } else pair(value)
    }
    val camera = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { allowed ->
        cameraError = !allowed
        scan = allowed
    }
    val back: () -> Unit = {
        if (scan || paste) { scan = false; paste = false; link = "" } else cancel?.invoke()
    }
    val canBack = !busy && (scan || paste || cancel != null)
    BackHandler(canBack, back)
    Surface(Modifier.fillMaxSize()) {
        Box(Modifier.safeDrawingPadding().imePadding(), contentAlignment = Alignment.Center) {
            Column(Modifier.widthIn(max = 480.dp).verticalScroll(rememberScrollState()).padding(28.dp, 56.dp),
                horizontalAlignment = Alignment.CenterHorizontally) {
                if (scan) {
                    Scanner(Modifier.fillMaxWidth().height(280.dp).clip(RoundedCornerShape(32.dp)),
                        onError = { scan = false; cameraError = true },
                        onCode = { scan = false; connect(it) })
                } else {
                    PairArt()
                }
                Spacer(Modifier.height(32.dp))
                Text(when {
                    scan -> "Point at the QR code"
                    paste -> "Paste your sign-in link"
                    else -> stringResource(R.string.pair_title)
                }, style = MaterialTheme.typography.headlineLarge, fontWeight = FontWeight.Bold, textAlign = TextAlign.Center)
                Spacer(Modifier.height(12.dp))
                Text(if (paste || scan) "Use a fresh code from Caudra on your computer. It expires after five minutes."
                    else stringResource(R.string.pair_intro), textAlign = TextAlign.Center,
                    color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyLarge)
                Spacer(Modifier.height(32.dp))
                if (busy) {
                    CircularProgressIndicator()
                } else {
                    val error = when {
                        denied -> "Allow local network access in Android Settings to reach this computer, or use a Caudra Connect link."
                        cameraError -> "Camera unavailable. Paste your sign-in link instead."
                        else -> problem
                    }
                    if (error != null) Text(error, Modifier.padding(bottom = 16.dp), color = MaterialTheme.colorScheme.error)
                    val action = Modifier.fillMaxWidth().heightIn(min = 56.dp)
                    if (paste) {
                        OutlinedTextField(link, { link = it }, Modifier.fillMaxWidth(),
                            label = { Text("Sign-in link") }, singleLine = true,
                            visualTransformation = PasswordVisualTransformation(),
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, autoCorrectEnabled = false))
                        Spacer(Modifier.height(16.dp))
                        Button({ val value = link.trim(); link = ""; connect(value) }, action, enabled = link.isNotBlank()) { Text("Connect") }
                    } else {
                        if (!scan) {
                            Button({ camera.launch(Manifest.permission.CAMERA) }, action) {
                                Icon(Icons.Rounded.QrCodeScanner, null)
                                Text(stringResource(R.string.scan), Modifier.padding(start = 10.dp))
                            }
                            Spacer(Modifier.height(12.dp))
                        }
                        FilledTonalButton({ paste = true; scan = false; cameraError = false }, action) {
                            Icon(Icons.Rounded.ContentPaste, null, Modifier.size(20.dp))
                            Text(stringResource(R.string.paste), Modifier.padding(start = 10.dp))
                        }
                    }
                    TextButton({ help = !help }, Modifier.padding(top = 12.dp)) { Text(stringResource(R.string.pair_help)) }
                    if (help) {
                        Text(stringResource(R.string.pair_steps))
                        Text(stringResource(R.string.clean_install), Modifier.padding(top = 12.dp), style = MaterialTheme.typography.bodySmall)
                    }
                }
            }
            if (canBack) IconButton(back, Modifier.align(Alignment.TopStart)) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
        }
    }
}

@Composable
private fun PairArt() {
    val colors = MaterialTheme.colorScheme
    Row(horizontalArrangement = Arrangement.spacedBy(7.dp), verticalAlignment = Alignment.CenterVertically) {
        Icon(Icons.Rounded.LaptopMac, null, Modifier.rotate(-8f).background(colors.primaryContainer, RoundedCornerShape(30.dp)).padding(20.dp).size(48.dp), colors.onPrimaryContainer)
        repeat(3) { Box(Modifier.size(6.dp).background(colors.primary.copy(alpha = 0.4f + 0.3f * it), CircleShape)) }
        Icon(Icons.Rounded.PhoneAndroid, null, Modifier.rotate(9f).background(colors.primary, RoundedCornerShape(25.dp)).padding(16.dp).size(38.dp), colors.onPrimary)
    }
}
