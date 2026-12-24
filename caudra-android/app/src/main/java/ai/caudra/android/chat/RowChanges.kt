package ai.caudra.android.chat

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.CallSplit
import androidx.compose.material.icons.automirrored.rounded.Undo
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Restore
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role as SemanticsRole
import androidx.compose.ui.unit.dp
import kotlin.io.encoding.Base64
import org.json.JSONArray
import org.json.JSONObject

internal const val FORK_FEATURE = "session/fork"
internal const val REWIND_FEATURE = "session/rewind"
internal const val RETRY_FEATURE = "session/retry"
internal const val REVERT_FEATURE = "session/revert"
internal const val REVERT_AT_FEATURE = "session/revertAt"
internal const val UNREVERT_FEATURE = "session/unrevert"
private const val UNDO_HINT = " You can undo it until another prompt starts."
private val messageKey = Regex("(user|agent|thought):([^:]+)(?::thought:(\\d{1,9}))?")

/** What a row's menu can do to the conversation it stands in. */
internal enum class RowChange(val label: String, val icon: ImageVector) {
    Undo("Undo the last revert", Icons.AutoMirrored.Rounded.Undo),
    Edit("Edit", Icons.Rounded.Edit),
    Retry("Retry", Icons.Rounded.Refresh),
    ForkBefore("Fork before this prompt", Icons.AutoMirrored.Rounded.CallSplit),
    Fork("Fork here", Icons.AutoMirrored.Rounded.CallSplit),
    Revert("Revert…", Icons.Rounded.Restore),
}

internal enum class RestoreMode(val wire: String, val label: String) {
    Both("both", "Conversation and files"),
    Conversation("conversation", "Conversation only"),
    Files("files", "Files only"),
}

internal class RowChanges(val offered: (Entry) -> List<RowChange>, val choose: (Entry, RowChange) -> Unit)

/** A session another one started, opened under [title] until the server names it. */
internal class Fork(val id: String, val title: String, val draft: Draft?, val warning: String?)

internal val Entry.prompt get() = this is Message && role == Role.User

/** Where the server finds this row again, or null where nothing can start from it. */
internal fun Entry.anchor(): JSONObject? {
    if (this is ToolCall) {
        val settled = status == ToolStatus.Done || status == ToolStatus.Failed && outcome != CANCELLED
        return if (settled) JSONObject().put("toolCallId", key.removePrefix(TOOL_KEY_PREFIX)) else null
    }
    val (role, id, part) = messageKey.matchEntire(key)?.destructured ?: return null
    if (MessageIds.createdAt(id) == null || (role == Role.Thought.prefix) != part.isNotEmpty()) return null
    return JSONObject().put("messageId", id).put("role", role).apply { if (part.isNotEmpty()) put("part", part.toInt()) }
}

private val ChatState.changeable get() = sessionId != null && phase == Phase.Ready && !sending
internal val ChatState.canUndoRevert get() =
    changeable && canSend && inFlight == null && pendingRevert && REVERT_AT_FEATURE in features && UNREVERT_FEATURE in features

internal fun ChatState.rowChanges(entry: Entry): List<RowChange> = buildList {
    if (!changeable) return@buildList
    val ready = canSend && inFlight == null
    val anywhere = REVERT_AT_FEATURE in features
    if (canUndoRevert) add(RowChange.Undo)
    if (entry.anchor() == null) return@buildList
    if (ready && entry.prompt) {
        if (REWIND_FEATURE in features) add(RowChange.Edit)
        if (RETRY_FEATURE in features && entries.lastOrNull { it.prompt }?.key == entry.key) add(RowChange.Retry)
    }
    if (FORK_FEATURE in features) {
        if (entry.prompt && !stopping) add(RowChange.ForkBefore)
        if (!entry.prompt && ready && anywhere) add(RowChange.Fork)
    }
    if (ready && anywhere && REVERT_FEATURE in features) add(RowChange.Revert)
}

/** What a revert came to, and whether it changed anything. */
internal fun restored(status: String?): Pair<String, Boolean> = when (status) {
    "applied" -> "Reverted." to true
    "rewound" -> "Reverted the conversation." to true
    "preview" -> "Revert preview ready. Nothing changed yet. Select Revert again to apply it." to false
    "unchanged" -> "Nothing to revert." to false
    else -> "The session refused the revert." to false
}

/** The prompt the server gave back as a draft, and whether all its attachments came with it. */
internal fun promptDraft(blocks: JSONArray): Pair<Draft, Boolean> {
    val files = mutableListOf<Attachment>()
    var complete = true
    fun attach(name: String?, bytes: () -> ByteArray) {
        try {
            files += readAttachment(name, bytes().inputStream())
        } catch (_: AttachmentException) {
            complete = false
        } catch (_: IllegalArgumentException) {
            complete = false
        }
    }
    val parts = List(blocks.length()) { blocks.optJSONObject(it) }.filterNotNull()
    val body = parts.mapNotNull { part ->
        when (part.text("type")) {
            "text" -> blockText(part)
            "resource_link" -> fileSuggestion(blockText(part)).insert
            else -> null
        }
    }
    val (own, attached) = attachedTexts(body.joinToString("\n"))
    attached.forEach { (name, text) -> attach(name) { text.encodeToByteArray() } }
    for (part in parts) when (part.text("type")) {
        "image" -> attach(null) { Base64.decode(part.text("data").orEmpty()) }
        "resource" -> {
            val resource = part.optJSONObject("resource") ?: continue
            attach(attachmentName(resource)) { resource.text("text")?.encodeToByteArray() ?: Base64.decode(resource.text("blob").orEmpty()) }
        }
    }
    return Draft(own, files) to complete
}

@Composable
internal fun EditPromptDialog(enabled: Boolean, confirm: () -> Unit, close: () -> Unit) = AlertDialog(
    onDismissRequest = close,
    title = { Text("Edit this prompt?") },
    text = { Text("This removes the prompt and everything after it from the conversation on every device. It replaces your current draft. Files are not reverted.") },
    dismissButton = { TextButton(close) { Text("Cancel") } },
    confirmButton = { TextButton({ close(); confirm() }, enabled = enabled) { Text("Edit prompt") } },
)

@Composable
internal fun RevertDialog(entry: Entry, canUndo: Boolean, enabled: Boolean, confirm: (RestoreMode) -> Unit, close: () -> Unit) {
    var mode by remember { mutableStateOf(RestoreMode.Both) }
    AlertDialog(
        onDismissRequest = close,
        title = { Text(if (entry.prompt) "Revert to before this prompt?" else "Revert to here?") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                val effect = if (entry.prompt) "This restores the conversation, the files, or both to before this prompt, on every device."
                else "This keeps the conversation through this row, restores the files to that point, or does both, on every device."
                Text(if (canUndo) effect + UNDO_HINT else effect, Modifier.padding(bottom = 8.dp))
                Column(Modifier.selectableGroup()) {
                    RestoreMode.entries.forEach { choice ->
                        Row(
                            Modifier.fillMaxWidth().heightIn(min = 48.dp).selectable(mode == choice, role = SemanticsRole.RadioButton) { mode = choice },
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            RadioButton(mode == choice, null)
                            Text(choice.label, Modifier.padding(start = 12.dp))
                        }
                    }
                }
            }
        },
        dismissButton = { TextButton(close) { Text("Cancel") } },
        confirmButton = { TextButton({ close(); confirm(mode) }, enabled = enabled) { Text("Revert") } },
    )
}
