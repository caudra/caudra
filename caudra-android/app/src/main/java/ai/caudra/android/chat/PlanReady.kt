package ai.caudra.android.chat

import ai.caudra.android.ActionLabel
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ChatBubbleOutline
import androidx.compose.material.icons.rounded.Checklist
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.RestartAlt
import androidx.compose.material3.Button
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.semantics.Role as SemanticsRole
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.dp

internal const val IMPLEMENT_PLAN = "_caudra/session/implementPlan"
internal const val PLAN_BLOCKER = "plan"
internal const val REFINE_PLAN = "Refine plan"
private const val CHOICES_SHARE = 0.4f
private val CHOICE_PADDING = PaddingValues(horizontal = 16.dp, vertical = 8.dp)

/** Every hub that says a plan waits can implement it where prompts queue. The feature named after it is offered only to
 * clients that also take back guidance a subagent never read. */
internal val ChatState.implementsPlans get() = "queue" in features
internal val ChatState.canImplementPlan get() = implementsPlans && sessionId != null && canSend && inFlight == null

/** The turn that wrote the plan on offer, by the prompt that started it. */
internal val ChatState.planTurn get() = entries.lastOrNull { it.prompt }?.key ?: sessionId

/** What to do with a finished plan. The choices make way for the keyboard. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun PlanReady(enabled: Boolean, implement: (clearContext: Boolean) -> Unit, refine: () -> Unit, ask: (() -> Unit)?) {
    val colors = MaterialTheme.colorScheme
    val focus = LocalFocusManager.current
    val typing = WindowInsets.isImeVisible
    var folded by rememberSaveable { mutableStateOf(false) }
    val open = !folded && !typing
    fun start(clearContext: Boolean) {
        focus.clearFocus()
        implement(clearContext)
    }
    val room = with(LocalDensity.current) { (LocalWindowInfo.current.containerSize.height * CHOICES_SHARE).toDp() }
    Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(20.dp), color = colors.surfaceContainer) {
        Column {
            Row(
                Modifier.fillMaxWidth().semantics(mergeDescendants = true) { stateDescription = if (open) "Expanded" else "Collapsed" }
                    .clickable(onClickLabel = if (open) "Collapse choices" else "Expand choices", role = SemanticsRole.Button) {
                        folded = open
                        if (typing) focus.clearFocus()
                    }.heightIn(min = 48.dp).padding(horizontal = 16.dp),
                verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Icon(Icons.Rounded.Checklist, null, Modifier.size(20.dp), tint = colors.primary)
                Text("Plan complete", Modifier.weight(1f), style = MaterialTheme.typography.titleSmall)
                Icon(if (open) Icons.Rounded.ExpandMore else Icons.Rounded.ExpandLess, null, Modifier.size(20.dp), tint = colors.onSurfaceVariant)
            }
            if (open) Column(
                Modifier.heightIn(max = room).verticalScroll(rememberScrollState()).padding(start = 12.dp, end = 12.dp, bottom = 8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Button({ start(false) }, Modifier.fillMaxWidth(), enabled, contentPadding = CHOICE_PADDING) {
                    Choice(Icons.Rounded.PlayArrow, "Implement plan", "Keeps this conversation")
                }
                FilledTonalButton({ start(true) }, Modifier.fillMaxWidth(), enabled, contentPadding = CHOICE_PADDING) {
                    Choice(Icons.Rounded.RestartAlt, "Clear context and implement", "New session with only the plan")
                }
                FlowRow(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    TextButton(refine, enabled = enabled) { ActionLabel(Icons.Rounded.Edit, REFINE_PLAN) }
                    if (ask != null) TextButton(ask, enabled = enabled) { ActionLabel(Icons.Rounded.ChatBubbleOutline, "Ask about the plan") }
                }
            }
        }
    }
}

@Composable
private fun Choice(icon: ImageVector, label: String, hint: String) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Icon(icon, null, Modifier.size(20.dp))
        Column {
            Text(label, style = MaterialTheme.typography.labelLarge)
            Text(hint, style = MaterialTheme.typography.bodySmall)
        }
    }
}
