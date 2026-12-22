package ai.caudra.android

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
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
import androidx.compose.foundation.text.selection.SelectionContainer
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
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull

private enum class PairStep { Start, Help, Scan, Paste }

@Composable
fun Pairing(busy: Boolean, problem: String?, cancel: (() -> Unit)?, pair: (String) -> Unit) {
    var step by rememberSaveable { mutableStateOf(PairStep.Start) }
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
        step = if (allowed) PairStep.Scan else PairStep.Start
    }
    val back: () -> Unit = {
        if (step == PairStep.Start) cancel?.invoke() else {
            step = PairStep.Start
            link = ""
        }
    }
    val canBack = !busy && (step != PairStep.Start || cancel != null)
    BackHandler(canBack, back)
    Surface(Modifier.fillMaxSize()) {
        Box(Modifier.safeDrawingPadding().imePadding(), contentAlignment = Alignment.Center) {
            Column(Modifier.widthIn(max = 480.dp).verticalScroll(rememberScrollState()).padding(28.dp, 40.dp),
                horizontalAlignment = Alignment.CenterHorizontally) {
                if (step == PairStep.Help) {
                    Text("Set up a hub", style = MaterialTheme.typography.headlineMedium)
                    SelectionContainer { Text(stringResource(R.string.pair_steps), Modifier.padding(vertical = 24.dp)) }
                    Button(back, Modifier.fillMaxWidth().heightIn(min = 56.dp)) { Text("Back to pairing") }
                    return@Column
                }
                if (step == PairStep.Scan) {
                    Scanner(Modifier.fillMaxWidth().height(280.dp).clip(RoundedCornerShape(32.dp)),
                        onError = { step = PairStep.Start; cameraError = true },
                        onCode = { step = PairStep.Start; connect(it) })
                } else {
                    PairArt()
                }
                Spacer(Modifier.height(24.dp))
                Text(when (step) {
                    PairStep.Scan -> "Point at the QR code"
                    PairStep.Paste -> "Paste your sign-in link"
                    else -> stringResource(R.string.pair_title)
                }, style = MaterialTheme.typography.headlineLarge, fontWeight = FontWeight.Bold, textAlign = TextAlign.Center)
                Spacer(Modifier.height(12.dp))
                Text(if (step != PairStep.Start) "Use a code from your own hub. It works once and expires in five minutes."
                    else stringResource(R.string.pair_intro), textAlign = TextAlign.Center,
                    color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyLarge)
                if (step == PairStep.Start && !busy) {
                    Spacer(Modifier.height(24.dp))
                    Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.surfaceContainer) {
                        Column(Modifier.padding(18.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            Text("Run this on the hub to get a QR code", style = MaterialTheme.typography.titleMedium)
                            SelectionContainer {
                                Text("caudra mobile setup", fontFamily = FontFamily.Monospace, color = MaterialTheme.colorScheme.primary)
                            }
                            Text("Already set up? Type /pair-phone in Caudra for a fresh code.", style = MaterialTheme.typography.bodyMedium)
                        }
                    }
                }
                Spacer(Modifier.height(24.dp))
                if (busy) {
                    CircularProgressIndicator()
                } else {
                    val error = when {
                        denied -> "Allow local network access in Android Settings to reach this hub, or use a Caudra Connect link."
                        cameraError -> "Camera unavailable. Paste your sign-in link instead."
                        else -> problem
                    }
                    if (error != null) Text(error, Modifier.padding(bottom = 16.dp), color = MaterialTheme.colorScheme.error)
                    val action = Modifier.fillMaxWidth().heightIn(min = 56.dp)
                    if (step == PairStep.Paste) {
                        OutlinedTextField(link, { link = it }, Modifier.fillMaxWidth(),
                            label = { Text("Sign-in link") }, singleLine = true,
                            visualTransformation = PasswordVisualTransformation(),
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, autoCorrectEnabled = false))
                        Spacer(Modifier.height(16.dp))
                        Button({ val value = link.trim(); link = ""; connect(value) }, action, enabled = link.isNotBlank()) { Text("Connect") }
                    } else {
                        if (step == PairStep.Start) {
                            Button({ camera.launch(Manifest.permission.CAMERA) }, action) {
                                Icon(Icons.Rounded.QrCodeScanner, null)
                                Text(stringResource(R.string.scan), Modifier.padding(start = 10.dp))
                            }
                            Spacer(Modifier.height(12.dp))
                        }
                        FilledTonalButton({ step = PairStep.Paste; cameraError = false }, action) {
                            Icon(Icons.Rounded.ContentPaste, null, Modifier.size(20.dp))
                            Text(stringResource(R.string.paste), Modifier.padding(start = 10.dp))
                        }
                    }
                    if (step == PairStep.Start) TextButton({ step = PairStep.Help }, Modifier.padding(top = 8.dp)) { Text(stringResource(R.string.pair_help)) }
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
