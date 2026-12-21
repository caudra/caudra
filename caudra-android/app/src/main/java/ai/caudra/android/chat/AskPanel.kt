package ai.caudra.android.chat

import android.graphics.BitmapFactory
import android.util.Base64
import androidx.compose.foundation.Image
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.Help
import androidx.compose.material.icons.rounded.CheckBox
import androidx.compose.material.icons.rounded.CheckBoxOutlineBlank
import androidx.compose.material.icons.rounded.RadioButtonChecked
import androidx.compose.material.icons.rounded.RadioButtonUnchecked
import androidx.compose.material3.Button
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.SecureFlagPolicy
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.flow.first

private const val PERMISSION_NEEDED = "Permission needed"
private const val QUESTION_ASKED = "Question"
private const val WAITING_SUFFIX = " waiting"
private const val WHOLE_FILE = "Whole file"
private const val OTHER_INPUT = "Other input"
private const val SCOPES = "Scopes"
private const val KEYS = "Keys"
private const val PREVIEW_LABEL = "The screen around the target"
private const val THIS_CALL_ONLY = "This decision applies to this call only."
private const val AS_LONG_AS_NAMED = "An allow below lasts as long as it says."
private const val REVIEW_ON_COMPUTER = "Review on the computer to allow this call."
private const val SCROLL_TO_ALLOW = "Scroll to the end to allow"
private const val REMEMBER = "Remember a decision"
private const val ALLOW_ONCE = "Allow once"
private const val DENY = "Deny"
private const val CONFIRM = "Confirm: "
private const val CANCEL = "Cancel"
private const val SEND = "Send"
private const val ADD_NOTE = "Add note"
private const val NOTE_LABEL = "Note for the agent"
private const val DISMISS = "Dismiss"
private const val DECLINE = "Decline"
private const val SCROLL_TO_ANSWER = "Scroll to the end to answer"
private const val ANSWER_EVERY = "Check your answers and fill in the required fields."
private const val ANSWER_ON_COMPUTER = "This app can't answer this question. Answer it on the computer, or dismiss it."
private const val UNSUPPORTED_REQUEST = "This app can't show this request in full. Answer it on the computer, or decline it."
private const val ALLOW_ALWAYS_KIND = "allow_always"
private const val PREVIEW_ASPECT = 240f / 108f
private const val MAX_PREVIEW_PIXELS = 4_194_304L
private const val DIFF_SAME = "  "
private const val DIFF_ADDED = "+ "
private const val DIFF_REMOVED = "- "
private val LEFT_TO_RIGHT = TextStyle(textDirection = TextDirection.Ltr, textAlign = TextAlign.Left)
private val ADDED_LIGHT = Color(0xFF15803D)
private val ADDED_DARK = Color(0xFF86EFAC)
private val REMOVED_LIGHT = Color(0xFFB91C1C)
private val REMOVED_DARK = Color(0xFFFCA5A5)
private val ADDED_BACKGROUND = Color(0x2610B981)
private val REMOVED_BACKGROUND = Color(0x26EF4444)

@Composable
internal fun AskPanel(ask: Ask, waiting: Int, controller: ChatController) {
    key(ask) {
        var review by remember { mutableIntStateOf(0) }
        val scroll = remember(review) { ScrollState(0) }
        var seen by remember(review) { mutableStateOf(false) }
        LaunchedEffect(scroll) {
            snapshotFlow { scroll.viewportSize > 0 && scroll.maxValue != Int.MAX_VALUE && scroll.value == scroll.maxValue }.first { it }
            seen = true
        }
        Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(24.dp), color = MaterialTheme.colorScheme.surfaceContainer) {
            Column(Modifier.padding(horizontal = 20.dp, vertical = 8.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) { AskHeading((ask as? PermissionAsk)?.review, waiting) }
                    if (ask is PermissionAsk) {
                        OutlinedButton({ ask.denyOnce?.let { controller.select(ask, it, false) } ?: controller.dismiss(ask) }) { Text(DENY) }
                    } else {
                        TextButton({ controller.dismiss(ask) }) {
                            Text(if (ask is QuestionAsk && !ask.secret) DISMISS else DECLINE)
                        }
                    }
                }
                Column(Modifier.weight(1f, fill = false).verticalScroll(scroll).padding(vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    when (ask) {
                        is PermissionAsk -> PermissionCard(ask, seen, controller)
                        is QuestionAsk -> QuestionCard(ask, seen, controller) { review++ }
                        is UnsupportedAsk -> {
                            Text(ask.message, style = MaterialTheme.typography.bodyLarge)
                            Muted(UNSUPPORTED_REQUEST)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun AskHeading(review: PermissionReview?, waiting: Int) {
    val colors = MaterialTheme.colorScheme
    val label = if (review == null) QUESTION_ASKED else PERMISSION_NEEDED
    Row(verticalAlignment = Alignment.CenterVertically) {
        if (review != null) {
            val kind = when (review.action) {
                is PermissionAction.Command -> "execute"
                is PermissionAction.Diff -> "edit"
                null -> "permission"
            }
            ToolIcon(toolIcon(review.tool, kind), ToolTone.Approval)
        } else Icon(Icons.AutoMirrored.Rounded.Help, null, Modifier.size(18.dp), tint = colors.primary)
        Text(label, Modifier.weight(1f).padding(start = 8.dp), style = MaterialTheme.typography.labelLarge, color = colors.primary)
        if (waiting > 1) Text("$waiting$WAITING_SUFFIX", style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant)
    }
}

@Composable
private fun Evidence(content: @Composable ColumnScope.() -> Unit) {
    SelectionContainer {
        Column(
            Modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(10.dp),
            content = content,
        )
    }
}

@Composable
private fun Muted(text: String) {
    Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
private fun Shown(text: String, shell: Boolean = false) {
    val colors = MaterialTheme.colorScheme
    Text(
        if (shell) shellText(text) else AnnotatedString(text),
        Modifier.fillMaxWidth().clip(RoundedCornerShape(10.dp)).background(colors.surfaceContainerHigh).padding(10.dp),
        style = MaterialTheme.typography.bodySmall.merge(LEFT_TO_RIGHT),
        fontFamily = FontFamily.Monospace,
    )
}

@Composable
private fun ClippedBlock(clipped: Clipped<String>, lineCount: Int? = null, shell: Boolean = false) {
    lineCount?.let(::linesNote)?.let { Muted(it) }
    Shown(clipped.shown, shell)
    if (!clipped.uncut) Muted(cutNote(clipped.hidden, clipped.uncounted))
}

@Composable
private fun Workdir(workdir: String) {
    Text("$WORKDIR: $workdir", style = MaterialTheme.typography.bodySmall.merge(LEFT_TO_RIGHT), color = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
private fun diffText(lines: List<DiffLine>): AnnotatedString {
    val colors = MaterialTheme.colorScheme
    val dark = colors.background.luminance() < 0.5f
    return remember(lines, dark, colors.onSurfaceVariant) {
        buildAnnotatedString {
            lines.forEachIndexed { index, line ->
                if (index > 0) append('\n')
                val (mark, style) = when (line.change) {
                    Change.Same -> DIFF_SAME to SpanStyle(color = colors.onSurfaceVariant)
                    Change.Added -> DIFF_ADDED to SpanStyle(color = if (dark) ADDED_DARK else ADDED_LIGHT, background = ADDED_BACKGROUND)
                    Change.Removed -> DIFF_REMOVED to SpanStyle(color = if (dark) REMOVED_DARK else REMOVED_LIGHT, background = REMOVED_BACKGROUND)
                }
                withStyle(style) {
                    append(mark)
                    append(line.text)
                }
            }
        }
    }
}

@Composable
private fun ActionView(action: PermissionAction) {
    when (action) {
        is PermissionAction.Command -> {
            ClippedBlock(action.command, action.lineCount, shell = true)
            action.workdir?.let { Workdir(it) }
        }
        is PermissionAction.Diff -> {
            Text(
                if (action.wholeFile) "${action.path}  $WHOLE_FILE" else action.path,
                style = MaterialTheme.typography.bodyMedium.merge(LEFT_TO_RIGHT),
                fontFamily = FontFamily.Monospace,
            )
            linesNote(action.lineCount)?.let { Muted(it) }
            val colors = MaterialTheme.colorScheme
            Text(
                diffText(action.lines.shown),
                Modifier.fillMaxWidth().clip(RoundedCornerShape(10.dp)).background(colors.surfaceContainerHigh).padding(10.dp),
                style = MaterialTheme.typography.bodySmall.merge(LEFT_TO_RIGHT),
                fontFamily = FontFamily.Monospace,
            )
            action.finalLineBreak?.let { Muted(it.words) }
            if (!action.lines.uncut) Muted(cutNote(action.lines.hidden, action.lines.uncounted))
        }
    }
}

@Composable
private fun previewImage(data: String?): ImageBitmap? = remember(data) {
    data?.let {
        runCatching {
            val bytes = Base64.decode(it, Base64.DEFAULT)
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            if (bounds.outWidth.toLong() * bounds.outHeight !in 1..MAX_PREVIEW_PIXELS) return@runCatching null
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.asImageBitmap()
        }.getOrNull()
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun PermissionCard(ask: PermissionAsk, seen: Boolean, controller: ChatController) {
    val review = ask.review
    val colors = MaterialTheme.colorScheme
    val image = previewImage(review.preview?.image)
    val faithful = review.faithful && (review.preview?.image == null || image != null)
    var confirm by remember { mutableStateOf<PermissionOption?>(null) }
    val once = ask.allowOnce
    val lasting = ask.lasting
    Evidence {
        ask.requester?.let { Muted("Requested by $it") }
        Text(review.title, style = MaterialTheme.typography.titleMedium)
        review.place?.let { Muted(it) }
        image?.let {
            Image(
                it,
                PREVIEW_LABEL,
                Modifier.fillMaxWidth().aspectRatio(PREVIEW_ASPECT).clip(RoundedCornerShape(10.dp)).background(colors.surfaceContainerHigh),
                contentScale = ContentScale.Fit,
            )
        }
        review.preview?.keys?.let {
            Muted(KEYS)
            Shown(it)
        }
        review.action?.let { ActionView(it) }
        review.input?.let {
            Muted(OTHER_INPUT)
            ClippedBlock(it)
        }
        review.notes?.let { ClippedBlock(it) }
        if (review.scopes.isNotEmpty()) Muted(SCOPES)
        review.scopes.forEach { scope ->
            ClippedBlock(scope.scope, scope.lineCount, shell = review.action is PermissionAction.Command)
            scope.workdir?.let { Workdir(it) }
        }
        review.targets.forEach { target ->
            Muted(target.heading)
            ClippedBlock(target.target, target.lineCount, shell = target.command)
            target.details.forEach { Muted(it) }
        }
    }
    Muted(if (!faithful) REVIEW_ON_COMPUTER else if (once != null) THIS_CALL_ONLY else AS_LONG_AS_NAMED)
    if (faithful && !seen && (once != null || lasting.any { it.kind == ALLOW_ALWAYS_KIND })) Muted(SCROLL_TO_ALLOW)
    if (faithful && once != null) Button({ controller.select(ask, once, seen) }, enabled = seen) { Text(ALLOW_ONCE) }
    if (faithful && lasting.isNotEmpty()) {
        Muted(REMEMBER)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            lasting.forEach { option ->
                OutlinedButton({ confirm = option }, enabled = option.kind != ALLOW_ALWAYS_KIND || seen) { Text(option.name) }
            }
        }
        confirm?.let { chosen ->
            AlertDialog(onDismissRequest = { confirm = null }, title = { Text(CONFIRM + chosen.name) },
                text = { Text(review.title) },
                confirmButton = { Button({ controller.select(ask, chosen, seen, confirmed = true) }, enabled = !chosen.allows || seen) { Text(chosen.name) } },
                dismissButton = { TextButton({ confirm = null }) { Text(CANCEL) } })
        }
    }
}

@Composable
private fun QuestionCard(ask: QuestionAsk, seen: Boolean, controller: ChatController, reviewAgain: () -> Unit) {
    var drafts by remember { mutableStateOf(ask.questions.map { it.initialDraft() }) }
    var reviewing by remember { mutableStateOf(false) }
    var note by remember { mutableStateOf("") }
    var noting by remember { mutableStateOf(false) }
    val reply = ask.reply(drafts, note)
    if (ask.deferred) Muted("This question can wait. Dismissing it only hides it here.")
    val form = controller.formFor(ask)
    if (form != null) {
        val side = controller.side
        TextButton({ side.show(form) }) { Text("Ask about this") }
        if (side.about === form) {
            val state by controller.state.collectAsStateWithLifecycle()
            SideSheet(side, state, controller::askSide, controller::stopSide, controller::output, controller::reconnect,
                apply = {
                    controller.applySuggestion(ask, drafts, note)?.let {
                        drafts = it.drafts
                        note = it.note
                        reviewAgain()
                    }
                })
        }
    }
    Evidence {
        ask.sender?.let { Muted("Requested by $it") }
        Text(ask.title, style = MaterialTheme.typography.titleMedium)
        ask.questions.forEachIndexed { index, question ->
            if (question.header.isNotEmpty()) {
                Text(question.header, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary)
            }
            Text(question.text, style = MaterialTheme.typography.bodyLarge)
            if (ask.answerable) {
                val draft = drafts[index]
                val update = { next: QuestionDraft -> drafts = drafts.toMutableList().also { it[index] = next } }
                if (question.optional && !question.custom) Muted("Optional")
                question.choices.forEach { choice ->
                    ChoiceRow(choice, choice.label in draft.picked, question.multiple) { update(question.pick(draft, choice.label)) }
                }
                if (question.typed || question.custom) {
                    OutlinedTextField(
                        value = draft.typed,
                        onValueChange = { update(QuestionDraft(if (question.multiple) draft.picked else emptyList(), it)) },
                        label = { Text(if (question.choices.isEmpty()) "Your answer" else "Other answer") },
                        modifier = Modifier.fillMaxWidth(),
                        singleLine = question.answer is AnswerKind.Number,
                        keyboardOptions = KeyboardOptions(
                            keyboardType = if (question.answer is AnswerKind.Number) KeyboardType.Decimal else KeyboardType.Text,
                        ),
                    )
                }
            }
        }
    }
    if (ask.canEnterSecret) {
        SecretEntry(ask, seen, controller)
        return
    }
    when {
        !ask.answerable -> Muted(ANSWER_ON_COMPUTER)
        !seen -> Muted(SCROLL_TO_ANSWER)
        reply == null -> Muted(ANSWER_EVERY)
    }
    if (!ask.answerable) return
    if (ask.takesNote) {
        if (noting || note.isNotBlank()) {
            OutlinedTextField(note, { note = it }, Modifier.fillMaxWidth(), label = { Text(NOTE_LABEL) })
        } else TextButton({ noting = true }) { Text(ADD_NOTE) }
    }
    val skips = drafts.any { it.picked.isEmpty() && it.typed.isBlank() }
    Button({ if (skips) reviewing = true else controller.submit(ask, drafts, seen, note) }, enabled = seen && reply != null) {
        Text(if (skips && reply != null) "Review answers" else SEND)
    }
    if (reviewing) AlertDialog(onDismissRequest = { reviewing = false }, title = { Text("Send with unanswered questions?") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                ask.questions.forEachIndexed { index, question ->
                    Text(question.text, style = MaterialTheme.typography.titleSmall)
                    Text(question.labels(drafts[index]).orEmpty().joinToString().ifEmpty { "No answer" })
                }
            }
        },
        confirmButton = { Button({ controller.submit(ask, drafts, seen, note) }) { Text(SEND) } },
        dismissButton = { TextButton({ reviewing = false }) { Text("Keep editing") } })
}

@Composable
private fun ChoiceRow(choice: Choice, selected: Boolean, multiple: Boolean, onClick: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val icon = when {
        multiple && selected -> Icons.Rounded.CheckBox
        multiple -> Icons.Rounded.CheckBoxOutlineBlank
        selected -> Icons.Rounded.RadioButtonChecked
        else -> Icons.Rounded.RadioButtonUnchecked
    }
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(16.dp))
            .background(if (selected) colors.secondaryContainer else colors.surfaceContainerHigh)
            .selectable(selected = selected, onClick = onClick)
            .padding(horizontal = 14.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Icon(icon, null, Modifier.size(20.dp), tint = if (selected) colors.primary else colors.onSurfaceVariant)
        Column(Modifier.weight(1f)) {
            Text(choice.label, style = MaterialTheme.typography.bodyLarge)
            if (choice.description.isNotEmpty()) Muted(choice.description)
        }
    }
}

@Composable
private fun SecretEntry(ask: QuestionAsk, seen: Boolean, controller: ChatController) {
    var entering by remember { mutableStateOf(false) }
    if (ask.replacesSecret) Muted("This replaces the current value of ${ask.secretName} in this session.")
    Button({ entering = true }, enabled = seen) { Text("Enter secret") }
    if (!entering) return
    var secret by remember { mutableStateOf("") }
    AlertDialog(onDismissRequest = { entering = false }, properties = DialogProperties(securePolicy = SecureFlagPolicy.SecureOn),
        title = { Text("Use for this session only") },
        text = {
            OutlinedTextField(secret, { secret = it }, label = { Text(ask.secretName.orEmpty()) }, singleLine = true,
                visualTransformation = PasswordVisualTransformation(),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, autoCorrectEnabled = false))
        },
        confirmButton = { Button({ controller.submitSecret(ask, secret, seen); secret = "" }, enabled = seen && secret.isNotEmpty()) { Text("Use secret") } },
        dismissButton = { TextButton({ entering = false }) { Text(CANCEL) } })
}
