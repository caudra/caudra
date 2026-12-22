package ai.caudra.android.terminal

import ai.caudra.android.ActionLabel
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.rememberScrollState
import ai.caudra.android.LocalPhone
import android.view.HapticFeedbackConstants
import android.view.KeyEvent
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardReturn
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.SelectAll
import androidx.compose.material.icons.rounded.ContentPaste
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.Keyboard
import androidx.compose.material.icons.rounded.KeyboardHide
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.ripple
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.delay

private const val REPEAT_MS = 75L

@Composable
fun TerminalScreen(link: TerminalLink, onBack: () -> Unit, switch: () -> Unit) = key(link) {
    val context = LocalContext.current
    val size = LocalPhone.current.terminalSize
    val terminal = remember { TerminalView(context, link, size) }
    var composing by remember { mutableStateOf(false) }
    var draft by remember { mutableStateOf("") }
    val keyboard = WindowInsets.ime.getBottom(LocalDensity.current) > 0
    DisposableEffect(terminal) { onDispose { terminal.close() } }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(link, lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            var first = true
            link.run { bytes, replay ->
                terminal.output(bytes, replay, first)
                first = false
            }
        }
    }

    Surface(Modifier.fillMaxSize()) {
        Column(Modifier.windowInsetsPadding(WindowInsets.safeDrawing)) {
            if (terminal.selecting) {
                Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()), verticalAlignment = Alignment.CenterVertically) {
                    IconButton(onClick = terminal::clearSelection) { Icon(Icons.Rounded.Close, "Clear selection") }
                    TextButton(onClick = terminal::selectAll) { ActionLabel(Icons.Rounded.SelectAll, "Select all") }
                    TextButton(onClick = { terminal.copySelection() }) { ActionLabel(Icons.Rounded.ContentCopy, "Copy") }
                    TextButton(onClick = { terminal.paste() }) { ActionLabel(Icons.Rounded.ContentPaste, "Paste") }
                }
            } else Row(Modifier.padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
                Column(Modifier.weight(1f).clickable(onClickLabel = "Switch terminal", onClick = switch).padding(vertical = 12.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text(link.title, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        Icon(Icons.Rounded.ExpandMore, "Switch terminal")
                    }
                    if (!link.connected) Text(
                        link.status, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 2, overflow = TextOverflow.Ellipsis,
                    )
                }
                IconButton(onClick = { terminal.paste() }) { Icon(Icons.Rounded.ContentPaste, "Paste") }
                IconButton(onClick = {
                    composing = !composing
                    if (!composing) {
                        terminal.keyboard(false)
                        terminal.requestFocusFromTouch()
                    }
                }) {
                    Icon(if (composing) Icons.Rounded.Close else Icons.Rounded.Edit, "Compose")
                }
                IconButton(onClick = {
                    composing = false
                    terminal.keyboard(!keyboard)
                }) {
                    if (keyboard) Icon(Icons.Rounded.KeyboardHide, "Hide keyboard")
                    else Icon(Icons.Rounded.Keyboard, "Show keyboard")
                }
            }
            AndroidView(
                factory = { terminal },
                modifier = Modifier.fillMaxWidth().weight(1f),
            )
            LaunchedEffect(terminal) { terminal.requestFocus() }
            if (composing) {
                val focus = remember { FocusRequester() }
                LaunchedEffect(focus) { focus.requestFocus() }
                Row(Modifier.padding(horizontal = 8.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                    OutlinedTextField(
                        value = draft, onValueChange = { draft = it },
                        modifier = Modifier.weight(1f).focusRequester(focus),
                        placeholder = { Text("Type a command", maxLines = 1) }, maxLines = 3,
                    )
                    TextButton(onClick = { if (terminal.insert(draft, false)) draft = "" }, enabled = draft.isNotEmpty()) {
                        Text("Insert")
                    }
                    FilledTonalButton(onClick = { if (terminal.insert(draft, true)) draft = "" }) { Text("Send") }
                }
            } else {
                ExtraKeys(terminal)
            }
        }
    }
    if (terminal.pendingCopy != null) AlertDialog(
        onDismissRequest = { terminal.answerCopy(false) },
        title = { Text("Allow this terminal to copy text to your clipboard?") },
        confirmButton = { TextButton(onClick = { terminal.answerCopy(true) }) { Text("Allow once") } },
        dismissButton = { TextButton(onClick = { terminal.answerCopy(false) }) { Text("Don't allow") } },
    )
}

@Composable
private fun ExtraKeys(terminal: TerminalView) {
    Column(Modifier.padding(2.dp)) {
        Row {
            Key("Esc", "Escape", hint = "~", alternate = { terminal.type("~") }) { terminal.key(KeyEvent.KEYCODE_ESCAPE) }
            Key("Tab", hint = "⇤", alternate = { terminal.type("\u001b[Z") }) { terminal.key(KeyEvent.KEYCODE_TAB) }
            LatchKey("Ctrl", terminal.ctrl) { terminal.ctrl = it }
            LatchKey("Alt", terminal.alt) { terminal.alt = it }
            Key("Home") { terminal.key(KeyEvent.KEYCODE_MOVE_HOME) }
            Key("↑", "Up", repeat = true) { terminal.key(KeyEvent.KEYCODE_DPAD_UP) }
            Key("End") { terminal.key(KeyEvent.KEYCODE_MOVE_END) }
            Key("PgUp", "Page up", repeat = true) { terminal.key(KeyEvent.KEYCODE_PAGE_UP) }
        }
        Row {
            Key("/", hint = "\\", alternate = { terminal.type("\\") }) { terminal.type("/") }
            Key("-", hint = "|", alternate = { terminal.type("|") }) { terminal.type("-") }
            Key("Enter", weight = 2f) { terminal.key(KeyEvent.KEYCODE_ENTER) }
            Key("←", "Left", repeat = true) { terminal.key(KeyEvent.KEYCODE_DPAD_LEFT) }
            Key("↓", "Down", repeat = true) { terminal.key(KeyEvent.KEYCODE_DPAD_DOWN) }
            Key("→", "Right", repeat = true) { terminal.key(KeyEvent.KEYCODE_DPAD_RIGHT) }
            Key("PgDn", "Page down", repeat = true) { terminal.key(KeyEvent.KEYCODE_PAGE_DOWN) }
        }
    }
}

@Composable
private fun RowScope.LatchKey(label: String, latch: Latch, set: (Latch) -> Unit) {
    Key(label, latch = latch, alternate = { set(Latch.Locked) }) {
        set(if (latch == Latch.Off) Latch.Next else Latch.Off)
    }
}

@Composable
private fun RowScope.Key(
    label: String,
    description: String = label,
    latch: Latch? = null,
    repeat: Boolean = false,
    weight: Float = 1f,
    hint: String? = null,
    alternate: (() -> Unit)? = null,
    press: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val view = LocalView.current
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    var repeating by remember { mutableStateOf(false) }
    LaunchedEffect(pressed, repeating) {
        if (!pressed) repeating = false
        while (repeating && pressed) {
            press()
            delay(REPEAT_MS)
        }
    }
    val active = latch == Latch.Next || latch == Latch.Locked
    Box(
        Modifier.weight(weight).height(46.dp).padding(2.dp)
            .clip(MaterialTheme.shapes.small)
            .background(if (active) colors.primary else colors.surfaceContainerHigh)
            .semantics {
                contentDescription = description
                if (latch != null) stateDescription = when (latch) {
                    Latch.Off -> "Off"
                    Latch.Next -> "Next key"
                    Latch.Locked -> "Locked"
                }
            }
            .combinedClickable(
                interactionSource = interactions, indication = ripple(), role = Role.Button,
                onLongClickLabel = when {
                    repeat -> "Repeat"
                    latch != null -> "Lock"
                    label == "Tab" -> "Shift+Tab"
                    else -> hint
                },
                onLongClick = if (repeat) ({ repeating = true }) else alternate,
                onClick = {
                    view.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                    press()
                },
            ),
        contentAlignment = Alignment.Center,
    ) {
        val color = if (active) colors.onPrimary else colors.onSurface
        if (label == "Enter") Icon(Icons.AutoMirrored.Rounded.KeyboardReturn, null, tint = color)
        else Text(
            label, Modifier.clearAndSetSemantics {}, color = color, maxLines = 1,
            style = if (label.length == 1) MaterialTheme.typography.titleMedium else MaterialTheme.typography.labelSmall,
        )
        if (hint != null) Text(
            hint, Modifier.align(Alignment.TopEnd).padding(end = 4.dp).clearAndSetSemantics {},
            color = colors.onSurfaceVariant, style = MaterialTheme.typography.labelSmall,
        )
        if (latch == Latch.Locked) Box(Modifier.align(Alignment.BottomCenter).fillMaxWidth(0.5f).height(3.dp).background(color))
    }
}
