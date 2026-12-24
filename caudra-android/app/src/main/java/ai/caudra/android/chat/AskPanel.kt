package ai.caudra.android.chat

import ai.caudra.android.ActionLabel
import ai.caudra.android.review.plural
import android.graphics.BitmapFactory
import android.util.Base64
import android.widget.Toast
import androidx.compose.foundation.Image
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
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
import androidx.compose.material.icons.automirrored.rounded.Send
import androidx.compose.material.icons.rounded.AutoAwesome
import androidx.compose.material.icons.rounded.ChatBubbleOutline
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.CheckBox
import androidx.compose.material.icons.rounded.CheckBoxOutlineBlank
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.EditNote
import androidx.compose.material.icons.rounded.Key
import androidx.compose.material.icons.rounded.RadioButtonChecked
import androidx.compose.material.icons.rounded.RadioButtonUnchecked
import androidx.compose.material3.Button
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.HorizontalDivider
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
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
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
private const val REVIEW_ON_WEB = "Review this call in the web app to allow it."
private const val SCROLL_TO_ALLOW = "Scroll to the end to allow"
private const val REMEMBER = "Remember a decision"
private const val ALLOW_ONCE = "Allow once"
private const val DENY = "Deny"
private const val CONFIRM = "Confirm: "
private const val CANCEL = "Cancel"
private const val SEND = "Send answer"
private const val SEND_ALL = "Send answers"
private const val REVIEW_ANSWERS = "Review answers"
private const val MAX_HEADING = 28
private val ACTION_PADDING = PaddingValues(horizontal = 12.dp, vertical = 10.dp)
private const val ADD_NOTE = "Add note"
private const val NOTE_LABEL = "Note for the agent"
private const val DISMISS = "Dismiss"
private const val DECLINE = "Decline"
private const val SCROLL_TO_ANSWER = "Scroll to the end to answer"
private const val ANSWER_EVERY = "Check your answers and fill in the required fields."
private const val ANSWER_ON_WEB = "Answer this question in the web app, or dismiss it here."
private const val UNSUPPORTED_REQUEST = "This app can’t show the full request. Answer it in the web app, or decline it here."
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
                val heading = (ask as? QuestionAsk)?.takeIf { it.takesNote && it.answerable }
                    ?.questions?.singleOrNull()?.header?.takeIf { it.isNotBlank() && it.length <= MAX_HEADING }
                Row(Modifier.heightIn(min = 40.dp), verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) { AskHeading((ask as? PermissionAsk)?.review, waiting, heading) }
                    if (ask !is PermissionAsk && !(ask is QuestionAsk && ask.canEnterSecret)) {
                        TextButton({ controller.dismiss(ask) }) { Text(if (ask is QuestionAsk && !ask.secret) DISMISS else DECLINE) }
                    }
                }
                when (ask) {
                    is PermissionAsk -> PermissionCard(ask, scroll, seen, controller)
                    is QuestionAsk -> QuestionCard(ask, scroll, heading, seen, controller) { review++ }
                    is UnsupportedAsk -> ReviewBody(scroll) {
                        Text(ask.message, style = MaterialTheme.typography.bodyLarge)
                        Muted(UNSUPPORTED_REQUEST)
                    }
                }
            }
        }
    }
}

@Composable
private fun ColumnScope.ReviewBody(scroll: ScrollState, content: @Composable ColumnScope.() -> Unit) {
    Column(Modifier.weight(1f, fill = false).verticalScroll(scroll).padding(vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp), content = content)
}

@Composable
private fun Actions(scroll: ScrollState, hint: String?, content: @Composable RowScope.(Boolean) -> Unit) {
    if (scroll.canScrollForward) HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
    if (hint != null && scroll.canScrollForward) Muted(hint)
    BoxWithConstraints(Modifier.fillMaxWidth().padding(vertical = 4.dp)) {
        val compact = maxWidth < 296.dp * LocalDensity.current.fontScale
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp)) { content(compact) }
    }
}

@Composable
private fun AskHeading(review: PermissionReview?, waiting: Int, heading: String?) {
    val colors = MaterialTheme.colorScheme
    val label = heading ?: if (review == null) QUESTION_ASKED else PERMISSION_NEEDED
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
private fun ColumnScope.PermissionCard(ask: PermissionAsk, scroll: ScrollState, seen: Boolean, controller: ChatController) {
    val review = ask.review
    val image = previewImage(review.preview?.image)
    val faithful = review.faithful && (review.preview?.image == null || image != null)
    var confirm by remember { mutableStateOf<PermissionOption?>(null) }
    val once = ask.allowOnce
    val lasting = ask.lasting
    ReviewBody(scroll) {
        PermissionEvidence(ask, image)
        Muted(if (!faithful) REVIEW_ON_WEB else if (once != null) THIS_CALL_ONLY else AS_LONG_AS_NAMED)
        if (faithful && lasting.isNotEmpty()) {
            Muted(REMEMBER)
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                lasting.forEach { option ->
                    OutlinedButton({ confirm = option }, enabled = !option.allows || seen) { Text(option.name) }
                }
            }
        }
    }
    val needsReview = faithful && !seen && (once != null || lasting.any { it.allows })
    Actions(scroll, SCROLL_TO_ALLOW.takeIf { needsReview }) { compact ->
        OutlinedButton({ ask.denyOnce?.let { controller.select(ask, it, false) } ?: controller.dismiss(ask) },
            Modifier.weight(if (faithful && once != null) 0.7f else 1f)) { Text(DENY) }
        if (faithful && once != null) Button({ controller.select(ask, once, seen) }, Modifier.weight(1f), enabled = seen) {
            if (compact) Text(ALLOW_ONCE) else ActionLabel(Icons.Rounded.Check, ALLOW_ONCE)
        }
    }
    confirm?.let { chosen ->
        AlertDialog(onDismissRequest = { confirm = null }, title = { Text(CONFIRM + chosen.name) },
            text = { Text(review.title, Modifier.verticalScroll(rememberScrollState())) },
            confirmButton = { Button({ controller.select(ask, chosen, seen, confirmed = true) }, enabled = !chosen.allows || seen) { Text(chosen.name) } },
            dismissButton = { TextButton({ confirm = null }) { Text(CANCEL) } })
    }
}

@Composable
private fun PermissionEvidence(ask: PermissionAsk, image: ImageBitmap?) {
    val review = ask.review
    val colors = MaterialTheme.colorScheme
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
}

@Composable
private fun ColumnScope.QuestionCard(ask: QuestionAsk, scroll: ScrollState, heading: String?, seen: Boolean, controller: ChatController, reviewAgain: () -> Unit) {
    var drafts by remember { mutableStateOf(ask.questions.map { it.initialDraft() }) }
    var reviewing by remember { mutableStateOf(false) }
    var note by remember { mutableStateOf("") }
    var noting by remember { mutableStateOf(false) }
    val reply = ask.reply(drafts, note)
    val form = controller.formFor(ask)
    val context = LocalContext.current
    if (form != null) {
        val side = controller.side
        if (side.about === form) {
            val state by controller.state.collectAsStateWithLifecycle()
            SideSheet(side, state, controller::askSide, controller::stopSide, controller::output, controller::reconnect,
                apply = {
                    controller.applySuggestion(ask, drafts, note)?.let {
                        val filled = it.drafts.indices.count { index -> it.drafts[index] != drafts[index] }
                        Toast.makeText(context, if (filled == 0) "Reasons added to the note" else "${plural(filled, "answer")} filled in, not sent", Toast.LENGTH_SHORT).show()
                        drafts = it.drafts
                        note = it.note
                        reviewAgain()
                    }
                })
        }
    }
    ReviewBody(scroll) {
        if (ask.deferred) Muted("This question can wait. Dismissing it only hides it here.")
        ask.sender?.let { Muted("Requested by $it") }
        if (!ask.takesNote) Text(ask.title, style = MaterialTheme.typography.titleMedium)
        ask.questions.forEachIndexed { index, question ->
            if (question.header.isNotEmpty() && question.header != heading) {
                Text(question.header, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary)
            }
            SelectionContainer {
                val paragraph = remember(question) {
                    if (ask.takesNote && question.text.length <= PREVIEW_SOURCE_CHARS) parseMarkdown(question.text).singleOrNull() as? Block.Paragraph else null
                }
                val spans = paragraph?.spans?.takeIf { it.isNotEmpty() && it.none { span -> span.target != null } }
                Text(if (spans == null) AnnotatedString(question.text) else previewText(spans), style = MaterialTheme.typography.bodyLarge)
            }
            if (ask.answerable) {
                val draft = drafts[index]
                val update = { next: QuestionDraft -> drafts = drafts.toMutableList().also { it[index] = next } }
                var writing by remember { mutableStateOf(false) }
                if (question.optional && !question.custom) Muted("Optional")
                question.choices.forEach { choice ->
                    ChoiceRow(choice, choice.label in draft.picked, question.multiple) {
                        if (!question.multiple) writing = false
                        update(question.pick(draft, choice.label))
                    }
                }
                if (question.custom && !question.typed && !writing && draft.typed.isEmpty()) {
                    TextButton({
                        writing = true
                        if (!question.multiple) update(QuestionDraft(emptyList(), ""))
                    }) { ActionLabel(Icons.Rounded.Edit, "Write another answer") }
                } else if (question.typed || question.custom) {
                    val focus = remember { FocusRequester() }
                    LaunchedEffect(writing) { if (writing) focus.requestFocus() }
                    OutlinedTextField(
                        value = draft.typed,
                        onValueChange = { update(QuestionDraft(if (question.multiple) draft.picked else emptyList(), it)) },
                        label = { Text(if (question.choices.isEmpty()) "Your answer" else "Other answer") },
                        modifier = Modifier.fillMaxWidth().focusRequester(focus),
                        singleLine = question.answer is AnswerKind.Number,
                        keyboardOptions = KeyboardOptions(
                            keyboardType = if (question.answer is AnswerKind.Number) KeyboardType.Decimal else KeyboardType.Text,
                        ),
                    )
                }
            }
        }
        when {
            ask.canEnterSecret -> if (ask.replacesSecret) Muted("This replaces the current value of ${ask.secretName} in this session.")
            !ask.answerable -> Muted(ANSWER_ON_WEB)
            seen && reply == null -> Muted(ANSWER_EVERY)
        }
        if (ask.takesNote && note.isNotBlank()) Text(note, style = MaterialTheme.typography.bodyMedium)
    }
    if (form != null) FormHelp(form, controller)
    if (ask.canEnterSecret) return SecretEntry(ask, scroll, seen, controller)
    if (!ask.answerable) return
    val skips = drafts.any { it.picked.isEmpty() && it.typed.isBlank() }
    val send = if (ask.questions.size == 1) SEND else SEND_ALL
    val label = if (skips && reply != null) REVIEW_ANSWERS else send
    Actions(scroll, SCROLL_TO_ANSWER.takeUnless { seen }) { compact ->
        if (ask.takesNote) OutlinedButton({ noting = true }, contentPadding = ACTION_PADDING) {
            val action = if (note.isBlank()) ADD_NOTE else "Edit note"
            if (compact) Text(action) else ActionLabel(Icons.Rounded.EditNote, action)
        }
        Button({ if (skips) reviewing = true else controller.submit(ask, drafts, seen, note) }, Modifier.weight(1f),
            contentPadding = ACTION_PADDING, enabled = seen && reply != null) {
            if (compact || skips) Text(label) else ActionLabel(Icons.AutoMirrored.Rounded.Send, label)
        }
    }
    if (noting) {
        var edit by remember { mutableStateOf(note) }
        val focus = remember { FocusRequester() }
        AlertDialog(onDismissRequest = { noting = false }, title = { Text(NOTE_LABEL) },
            text = {
                OutlinedTextField(edit, { edit = it }, Modifier.fillMaxWidth().focusRequester(focus), minLines = 2, maxLines = 6)
                LaunchedEffect(focus) { focus.requestFocus() }
            },
            confirmButton = { Button({ note = edit.trim(); noting = false }, enabled = edit != note) {
                Text(if (note.isNotBlank() && edit.isBlank()) "Remove note" else "Save")
            } },
            dismissButton = { TextButton({ noting = false }) { Text(CANCEL) } })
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
        confirmButton = { Button({ controller.submit(ask, drafts, seen, note) }, enabled = seen) { Text(send) } },
        dismissButton = { TextButton({ reviewing = false }) { Text("Keep editing") } })
}

/** Asks about [form] in a side conversation, which can also fill it in. The agent sees neither. */
@Composable
private fun FormHelp(form: SideForm, controller: ChatController) {
    val side = controller.side
    val suggested = side.suggested(form)
    FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
        TextButton({ side.show(form) }, contentPadding = ACTION_PADDING) { ActionLabel(Icons.Rounded.ChatBubbleOutline, "Ask about this") }
        if (side.suggests(form)) TextButton({
            side.show(form)
            if (!suggested && !side.busy) controller.askSide(SideQuestion("", SideAction.Suggest, form))
        }, contentPadding = ACTION_PADDING) { ActionLabel(Icons.Rounded.AutoAwesome, if (suggested) "View suggestion" else SUGGEST) }
    }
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
private fun SecretEntry(ask: QuestionAsk, scroll: ScrollState, seen: Boolean, controller: ChatController) {
    var entering by remember { mutableStateOf(false) }
    Actions(scroll, SCROLL_TO_ANSWER.takeUnless { seen }) { compact ->
        OutlinedButton({ controller.dismiss(ask) }) { Text(DECLINE) }
        Button({ entering = true }, Modifier.weight(1f), enabled = seen) {
            if (compact) Text("Enter secret") else ActionLabel(Icons.Rounded.Key, "Enter secret")
        }
    }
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
