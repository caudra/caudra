package ai.caudra.android.chat

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.HelpOutline
import androidx.compose.material.icons.automirrored.rounded.MenuBook
import androidx.compose.material.icons.automirrored.rounded.NoteAdd
import androidx.compose.material.icons.automirrored.rounded.ReceiptLong
import androidx.compose.material.icons.automirrored.rounded.Send
import androidx.compose.material.icons.rounded.AccountTree
import androidx.compose.material.icons.rounded.AddPhotoAlternate
import androidx.compose.material.icons.rounded.AssignmentInd
import androidx.compose.material.icons.rounded.AssignmentTurnedIn
import androidx.compose.material.icons.rounded.Block
import androidx.compose.material.icons.rounded.Bookmarks
import androidx.compose.material.icons.rounded.Build
import androidx.compose.material.icons.rounded.Campaign
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Checklist
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Code
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.ContentPasteSearch
import androidx.compose.material.icons.rounded.DataObject
import androidx.compose.material.icons.rounded.Delete
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.DeviceHub
import androidx.compose.material.icons.rounded.Difference
import androidx.compose.material.icons.rounded.Draw
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.Extension
import androidx.compose.material.icons.rounded.FileOpen
import androidx.compose.material.icons.rounded.FindInPage
import androidx.compose.material.icons.rounded.Flag
import androidx.compose.material.icons.rounded.FolderCopy
import androidx.compose.material.icons.rounded.Forum
import androidx.compose.material.icons.rounded.Functions
import androidx.compose.material.icons.rounded.History
import androidx.compose.material.icons.rounded.Html
import androidx.compose.material.icons.rounded.Hub
import androidx.compose.material.icons.rounded.Image
import androidx.compose.material.icons.rounded.IntegrationInstructions
import androidx.compose.material.icons.rounded.Key
import androidx.compose.material.icons.rounded.Language
import androidx.compose.material.icons.rounded.Layers
import androidx.compose.material.icons.rounded.Memory
import androidx.compose.material.icons.rounded.MyLocation
import androidx.compose.material.icons.rounded.PictureAsPdf
import androidx.compose.material.icons.rounded.Psychology
import androidx.compose.material.icons.rounded.Repeat
import androidx.compose.material.icons.rounded.Route
import androidx.compose.material.icons.rounded.Schedule
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Shield
import androidx.compose.material.icons.rounded.SmartToy
import androidx.compose.material.icons.rounded.TableChart
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material.icons.rounded.TextFields
import androidx.compose.material.icons.rounded.Topic
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material.icons.rounded.Warning
import androidx.compose.material.icons.rounded.Web
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.AbsoluteAlignment
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.unit.dp

internal fun toolIcon(name: String?, kind: String? = null, body: ToolBody? = null): ImageVector = when (name) {
    "file_read" -> Icons.Rounded.Description
    "file_glob" -> Icons.Rounded.FolderCopy
    "file_grep" -> Icons.Rounded.FindInPage
    "file_write" -> Icons.AutoMirrored.Rounded.NoteAdd
    "file_edit" -> Icons.Rounded.Edit
    "file_apply_patch" -> Icons.Rounded.Difference
    "file_index" -> Icons.Rounded.AccountTree
    "websearch" -> Icons.Rounded.Search
    "webfetch" -> Icons.Rounded.Language
    "source_code_context" -> Icons.Rounded.MyLocation
    "source_code_refs" -> Icons.Rounded.DeviceHub
    "code_intel" -> Icons.Rounded.IntegrationInstructions
    "execution_environment" -> Icons.Rounded.Memory
    "shell" -> Icons.Rounded.Terminal
    "batch" -> Icons.Rounded.Layers
    "browser" -> Icons.Rounded.Web
    "code" -> Icons.Rounded.Code
    "computer" -> Icons.Rounded.Computer
    "docs" -> Icons.Rounded.FileOpen
    "drawing" -> Icons.Rounded.Draw
    "graph" -> Icons.Rounded.Hub
    "html_render" -> if (body is ArtifactSource && body.svg) Icons.Rounded.Draw else Icons.Rounded.Html
    "image_generate" -> Icons.Rounded.AddPhotoAlternate
    "view_image" -> Icons.Rounded.Image
    "list_sessions" -> Icons.Rounded.Forum
    "memory" -> Icons.Rounded.Bookmarks
    "pdf" -> Icons.Rounded.PictureAsPdf
    "plan" -> Icons.Rounded.Route
    "publish_message" -> Icons.Rounded.Campaign
    "question" -> Icons.AutoMirrored.Rounded.HelpOutline
    "read_topic" -> Icons.Rounded.Topic
    "request_secret" -> Icons.Rounded.Key
    "send_message" -> Icons.AutoMirrored.Rounded.Send
    "sheet" -> Icons.Rounded.TableChart
    "skill" -> Icons.AutoMirrored.Rounded.MenuBook
    "task" -> Icons.Rounded.SmartToy
    "task_control" -> Icons.Rounded.Tune
    "todo_write" -> Icons.Rounded.Checklist
    "tool_output" -> Icons.AutoMirrored.Rounded.ReceiptLong
    "typst" -> Icons.Rounded.TextFields
    "commission" -> Icons.Rounded.AssignmentInd
    "work_assignment" -> Icons.Rounded.AssignmentTurnedIn
    "python_execution" -> Icons.Rounded.Functions
    "sessions" -> Icons.Rounded.History
    "automation" -> Icons.Rounded.Repeat
    "report_to_parent" -> Icons.Rounded.Flag
    "structured_output" -> Icons.Rounded.DataObject
    else -> when {
        name?.startsWith("mcp__") == true -> Icons.Rounded.Extension
        body is ArtifactSource -> if (body.svg) Icons.Rounded.Draw else Icons.Rounded.Html
        body is ToolBody.Media -> Icons.Rounded.Image
        body is ToolBody.Shell || kind == "execute" -> Icons.Rounded.Terminal
        body is ToolBody.Calls -> Icons.Rounded.Layers
        body is ToolBody.Changes || kind == "edit" -> Icons.Rounded.Edit
        body is ToolBody.Read || kind == "read" -> Icons.Rounded.Description
        body is ToolBody.Search || kind == "search" -> Icons.Rounded.ContentPasteSearch
        kind == "delete" -> Icons.Rounded.Delete
        kind == "think" -> Icons.Rounded.Psychology
        kind == "fetch" -> Icons.Rounded.Language
        kind == "permission" -> Icons.Rounded.Shield
        else -> Icons.Rounded.Build
    }
}

@Composable
internal fun ToolIcon(icon: ImageVector, tone: ToolTone? = null) {
    val colors = MaterialTheme.colorScheme
    Box(Modifier.size(32.dp).clearAndSetSemantics {}) {
        Icon(icon, null, Modifier.align(AbsoluteAlignment.BottomLeft).size(24.dp), tint = colors.onSurfaceVariant)
        if (tone != null) Box(
            Modifier.align(AbsoluteAlignment.TopRight).size(18.dp).background(colors.surface, CircleShape),
            contentAlignment = Alignment.Center,
        ) {
            val mark = Modifier.size(14.dp)
            when (tone) {
                ToolTone.Running -> CircularProgressIndicator(mark, strokeWidth = 2.dp, trackColor = colors.surfaceVariant)
                ToolTone.Done -> Icon(Icons.Rounded.Check, null, mark.background(diffPalette().added, CircleShape), colors.surface)
                ToolTone.Failed -> Icon(Icons.Rounded.Close, null, mark.background(colors.error, CircleShape), colors.onError)
                ToolTone.Warning -> Icon(Icons.Rounded.Warning, null, mark, warningColor())
                ToolTone.Approval -> Icon(Icons.Rounded.Shield, null, mark, warningColor())
                ToolTone.Cancelled -> Icon(Icons.Rounded.Block, null, mark, colors.onSurfaceVariant)
                ToolTone.Queued -> Icon(Icons.Rounded.Schedule, null, mark, colors.onSurfaceVariant)
                ToolTone.Drafting -> Icon(Icons.Rounded.Edit, null, mark, colors.primary)
            }
        }
    }
}
