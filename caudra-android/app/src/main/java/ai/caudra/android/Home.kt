package ai.caudra.android

import ai.caudra.android.chat.previewText
import ai.caudra.android.network.Session
import ai.caudra.android.notifications.FollowAction
import ai.caudra.android.notifications.LocalSessionFollows
import ai.caudra.android.notifications.SilenceIcon
import ai.caudra.android.spaces.LocalSpaces
import ai.caudra.android.spaces.SpaceTree
import ai.caudra.android.workspace.Catalog
import ai.caudra.android.workspace.Place
import ai.caudra.android.workspace.PlaceRow
import android.text.format.DateUtils
import java.text.DateFormat
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowForward
import androidx.compose.material.icons.rounded.Archive
import androidx.compose.material.icons.rounded.ChatBubbleOutline
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.CloudOff
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.FrontHand
import androidx.compose.material.icons.rounded.MoreVert
import androidx.compose.material.icons.rounded.NotificationsActive
import androidx.compose.material.icons.rounded.NotificationsOff
import androidx.compose.material.icons.rounded.PushPin
import androidx.compose.material.icons.rounded.PendingActions
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material.icons.rounded.ViewKanban
import androidx.compose.material3.Card
import androidx.compose.material3.Button
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlin.math.sign
import kotlinx.coroutines.CancellationException

private val SWIPE_DISTANCE = 96.dp
private const val ARCHIVE = "Archive"
private const val PIN = "Pin"
private const val UNPIN = "Unpin"
private const val PREVIEW_ROWS = 3
private const val MATCH_CONTEXT = 18

internal val Session.key get() = "$node/$id"
internal val LocalDrafts = compositionLocalOf { emptySet<String>() }
internal fun Session.contextLabel(spaces: SpaceTree?) =
    listOf(spaces?.nameOf(space).orEmpty(), project, machine.takeUnless { node == "self" }.orEmpty())
        .filter(String::isNotBlank).joinToString(" · ")

internal enum class Filter(val label: String) {
    All("All"), Waiting("Needs you"), Working("Working"), Finished("New results"), Recent("Recent")
}

internal val Session.group get() = when (status) {
    "waiting", "failed" -> Filter.Waiting
    "working" -> Filter.Working
    else -> if (unseen) Filter.Finished else Filter.Recent
}

private val Session.reason get() = when (status) {
    "waiting" -> when (blocker) {
        "permission" -> "Permission needed"
        "secret" -> "Secret needed"
        "question" -> "Question to answer"
        "auth" -> "Sign-in required"
        "plan" -> "Plan ready"
        "provider" -> "Provider not answering"
        else -> "Needs you"
    }
    "failed" -> "Turn failed"
    "unavailable" -> "Status unavailable"
    "working" -> if (mode == "plan") "Planning" else "Working"
    else -> if (unseen) "New result" else null
}

private val Session.steps get() = progress?.active?.takeIf { status == "working" || status == "waiting" }

internal val attentionOrder = compareBy<Session> {
    when {
        it.status == "waiting" -> when (it.blocker) {
            "plan" -> 1
            "provider" -> 2
            else -> 0
        }
        it.status == "failed" -> 3
        else -> 4
    }
}.thenBy { it.waitingSince ?: Long.MAX_VALUE }.thenBy { it.key }

internal data class Highlights(val lead: Session?, val sections: Map<Filter, List<Session>>)

internal fun highlights(sessions: List<Session>, last: String?): Highlights {
    val ordered = sessions.distinctBy { it.key }.sortedByDescending { it.updated }
    val lead = ordered.filter { it.group == Filter.Waiting }.minWithOrNull(attentionOrder)
        ?: ordered.firstOrNull { it.key == last } ?: ordered.firstOrNull()
    val others = ordered.filterNot { it == lead }.groupBy { it.group }
    return Highlights(lead, Filter.entries.mapNotNull { group -> others[group]?.let {
        group to if (group == Filter.Waiting) it.sortedWith(attentionOrder) else it
    } }.toMap())
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun RefreshableList(refreshing: Boolean, refresh: () -> Unit, padding: PaddingValues, content: LazyListScope.() -> Unit) {
    PullToRefreshBox(refreshing, refresh, Modifier.fillMaxSize()) {
        LazyColumn(Modifier.fillMaxSize(), contentPadding = padding, content = content)
    }
}

@Composable
internal fun Home(sessions: List<Session>, last: String?, open: (Session) -> Unit, show: (Filter) -> Unit,
    terminal: String? = null, resume: (() -> Unit)? = null, refreshing: Boolean = false, refresh: () -> Unit = {}) {
    val (lead, sections) = remember(sessions, last) { highlights(sessions, last) }
    val waiting = sessions.count { it.group == Filter.Waiting }
    RefreshableList(refreshing, refresh, PaddingValues(start = 20.dp, end = 20.dp, bottom = 108.dp)) {
        item("title") {
            if (waiting == 0) Heading(if (lead == null) "Your first session" else "Pick up where you left off")
            else Row(Modifier.clickable { show(Filter.Waiting) }, verticalAlignment = Alignment.CenterVertically) {
                Heading(if (waiting == 1) "1 needs you" else "$waiting need you")
                Icon(Icons.AutoMirrored.Rounded.ArrowForward, "See all waiting sessions", Modifier.padding(start = 12.dp))
            }
        }
        if (lead == null) {
            item { Text("Start a chat to put an agent to work. Requests for your input will appear here.", color = MaterialTheme.colorScheme.onSurfaceVariant) }
        } else {
            item(lead.key) { Priority(lead) { open(lead) } }
        }
        fun section(group: Filter, rows: List<Session>) {
            if (group != Filter.Waiting || rows.size > 2) item(group) {
                Row(Modifier.fillMaxWidth().padding(top = 16.dp), verticalAlignment = Alignment.CenterVertically) {
                    val title = when (group) {
                        Filter.Waiting -> "Also needs you"
                        Filter.Finished -> "Finished since you looked"
                        else -> group.label
                    }
                    Text(title, Modifier.weight(1f).semantics { heading() },
                        style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
                    if (rows.size > PREVIEW_ROWS) TextButton({ show(group) }) { Text("See all") }
                }
            }
            items(rows.take(PREVIEW_ROWS), key = { it.key }) { SessionRow(it, open, grouped = true) }
        }
        sections[Filter.Waiting]?.let { section(Filter.Waiting, it) }
        if (terminal != null && resume != null) item("terminal") {
            Row(Modifier.fillMaxWidth().clickable(onClick = resume).padding(vertical = 16.dp),
                verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Icon(Icons.Rounded.Terminal, null, tint = MaterialTheme.colorScheme.primary)
                Column(Modifier.weight(1f)) {
                    Text("Resume terminal", style = MaterialTheme.typography.titleMedium)
                    Text(terminal, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                Icon(Icons.AutoMirrored.Rounded.ArrowForward, null)
            }
        }
        sections.forEach { (group, rows) ->
            if (group != Filter.Waiting) section(group, rows)
        }
    }
}

@Composable
internal fun OfflineHome(copy: SavedSessions?, refreshing: Boolean = false, reconnect: () -> Unit) {
    RefreshableList(refreshing, reconnect, PaddingValues(horizontal = 20.dp, vertical = 12.dp)) {
        item {
            Heading("You’re offline")
            Text("Reconnect to see the latest activity on your hub.")
            Button(reconnect, Modifier.padding(vertical = 16.dp)) { Text("Reconnect") }
        }
        if (copy != null && copy.rows.isNotEmpty()) {
            item {
                Text("Saved ${DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(copy.saved)} · Read only",
                    Modifier.padding(vertical = 12.dp).semantics { heading() }, style = MaterialTheme.typography.labelLarge)
            }
            items(copy.rows.sortedByDescending { it.updated }.take(MAX_SESSIONS)) { row ->
                Column(Modifier.fillMaxWidth().padding(vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text(previewText(row.title), style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    if (row.project.isNotBlank()) Text(row.project, style = MaterialTheme.typography.labelMedium)
                    if (row.preview.isNotBlank()) Text(previewText(row.preview), color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 3, overflow = TextOverflow.Ellipsis)
                }
            }
        }
    }
}

@Composable
private fun Heading(label: String) {
    Text(label, Modifier.padding(top = 12.dp, bottom = 20.dp).semantics { heading() },
        style = MaterialTheme.typography.headlineLarge, fontWeight = FontWeight.Bold)
}

@Composable
private fun Priority(session: Session, open: () -> Unit) {
    val follow = LocalSessionFollows.current?.action(session)
    val menu = remember(session.key, session.host) { mutableStateOf(false) }
    val waiting = session.group == Filter.Waiting
    val colors = MaterialTheme.colorScheme
    val steps = session.steps
    Card(shape = RoundedCornerShape(28.dp), colors = CardDefaults.cardColors(
        containerColor = if (waiting) colors.tertiaryContainer else colors.primaryContainer,
        contentColor = if (waiting) colors.onTertiaryContainer else colors.onPrimaryContainer)) {
        Column(Modifier.fillMaxWidth().sessionClicks(open, menu.takeIf { follow != null }).padding(20.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(if (session.status == "failed") Icons.Rounded.ErrorOutline else if (waiting) Icons.Rounded.FrontHand else Icons.Rounded.ChatBubbleOutline, null, Modifier.size(20.dp))
                Spacer(Modifier.width(8.dp))
                Text(session.contextLabel(LocalSpaces.current).ifBlank { "Session" }, Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.labelLarge)
                SilenceIcon(session)
                Timestamp(session)
            }
            Text(previewText(session.title), style = MaterialTheme.typography.headlineSmall, fontWeight = FontWeight.SemiBold, maxLines = 3, overflow = TextOverflow.Ellipsis)
            session.reason?.let { Text(it, style = MaterialTheme.typography.titleMedium) }
            if (!waiting && !session.unseen && session.key in LocalDrafts.current) {
                Text("Draft", style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.primary)
            } else if (steps == null && !waiting && session.hasReply && session.preview != session.title) {
                Text(previewText(session.preview), maxLines = 3, overflow = TextOverflow.Ellipsis)
            }
            Row(Modifier.fillMaxWidth().padding(top = 6.dp), Arrangement.SpaceBetween, Alignment.CenterVertically) {
                Surface(color = if (waiting) colors.onTertiaryContainer else colors.primary,
                    contentColor = if (waiting) colors.tertiaryContainer else colors.onPrimary, shape = CircleShape) {
                    Row(Modifier.padding(horizontal = 20.dp, vertical = 14.dp), verticalAlignment = Alignment.CenterVertically) {
                        Text(if (waiting) "Review" else "Continue", style = MaterialTheme.typography.labelLarge)
                        Icon(Icons.AutoMirrored.Rounded.ArrowForward, null, Modifier.padding(start = 12.dp).size(18.dp))
                    }
                }
                if (follow != null) SessionActions(session, menu, follow)
            }
        }
        if (steps != null) Box(Modifier.padding(start = 20.dp, end = 20.dp, bottom = 16.dp)) { StepLine(steps) }
    }
}

@Composable
private fun Timestamp(session: Session) {
    val now = System.currentTimeMillis()
    if (session.updated > 0) Text(if (now - session.updated < DateUtils.MINUTE_IN_MILLIS) "Just now" else
        DateUtils.getRelativeTimeSpanString(session.updated, now, DateUtils.MINUTE_IN_MILLIS, DateUtils.FORMAT_ABBREV_RELATIVE).toString(),
        style = MaterialTheme.typography.labelMedium)
}

internal enum class SessionChange { Pin, Archive }

internal fun openingFilter(sessions: List<Session>) = if (sessions.any { it.group == Filter.Waiting }) Filter.Waiting else Filter.All

private val Session.archivable get() = status != "waiting" && status != "working" && status != "unavailable"
private val Session.pinLabel get() = if (pinned) UNPIN else PIN

private fun Modifier.sessionClicks(open: () -> Unit, menu: MutableState<Boolean>?) =
    if (menu == null) clickable(onClick = open)
    else combinedClickable(onClick = open, onLongClickLabel = "Session actions", onLongClick = { menu.value = true })

@Composable
private fun SessionActions(session: Session, menu: MutableState<Boolean>, follow: FollowAction?,
    arrange: ((Session, SessionChange) -> Unit)? = null) {
    Box {
        IconButton({ menu.value = true }) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                if (follow?.following == true) Icon(Icons.Rounded.NotificationsActive, "Following live progress", Modifier.size(16.dp))
                Icon(Icons.Rounded.MoreVert, "Actions for ${previewText(session.title).text}")
            }
        }
        DropdownMenu(expanded = menu.value, onDismissRequest = { menu.value = false }) {
            if (follow != null) DropdownMenuItem(text = { Text(follow.label) }, enabled = follow.enabled, onClick = {
                menu.value = false
                follow.click()
            }, leadingIcon = { Icon(if (follow.following) Icons.Rounded.NotificationsOff else Icons.Rounded.NotificationsActive, null) })
            if (arrange != null) {
                DropdownMenuItem(text = { Text(session.pinLabel) }, onClick = {
                    menu.value = false
                    arrange(session, SessionChange.Pin)
                }, leadingIcon = { Icon(Icons.Rounded.PushPin, null) })
                DropdownMenuItem(text = { Text(ARCHIVE) }, enabled = session.archivable, onClick = {
                    menu.value = false
                    arrange(session, SessionChange.Archive)
                }, leadingIcon = { Icon(Icons.Rounded.Archive, null) })
            }
        }
    }
}

private class SwipeAction(val label: String, val icon: ImageVector, val run: () -> Unit)

@Composable
private fun SwipeRow(left: SwipeAction?, right: SwipeAction?, content: @Composable () -> Unit) {
    val slide = rememberSlide()
    val distance = with(LocalDensity.current) { SWIPE_DISTANCE.toPx() }
    val actions by rememberUpdatedState(left to right)
    val side by remember { derivedStateOf { slide.offset.sign } }
    val armed by remember(distance) { derivedStateOf { swipeSide(slide.offset, distance, actions.first != null, actions.second != null) != null } }
    val haptics = LocalHapticFeedback.current
    LaunchedEffect(armed) { if (armed) haptics.performHapticFeedback(HapticFeedbackType.GestureThresholdActivate) }
    val colors = MaterialTheme.colorScheme
    Box(Modifier.clipToBounds()) {
        (if (side < 0) left else if (side > 0) right else null)?.let { action ->
            Row(Modifier.matchParentSize().background(if (armed) colors.primaryContainer else colors.surfaceContainer).clearAndSetSemantics {}
                .padding(horizontal = 16.dp), Arrangement.spacedBy(8.dp, if (side < 0) Alignment.End else Alignment.Start), Alignment.CenterVertically) {
                val tint = if (armed) colors.onPrimaryContainer else colors.onSurfaceVariant
                Icon(action.icon, null, Modifier.size(20.dp), tint)
                Text(action.label, color = tint, style = MaterialTheme.typography.labelLarge)
            }
        }
        val swipes = left != null || right != null
        Box(Modifier.graphicsLayer { translationX = swipeShown(slide.offset, left != null, right != null) }
            .then(if (swipes) Modifier.background(colors.surface).pointerInput(distance) {
                detectSideSwipe({ slide.move(slide.offset + it) }) { lifted ->
                    val (leftAction, rightAction) = actions
                    val chosen = if (lifted) swipeSide(slide.offset, distance, leftAction != null, rightAction != null) else null
                    slide.settle(0f)
                    when (chosen) {
                        SwipeSide.Left -> leftAction?.run?.invoke()
                        SwipeSide.Right -> rightAction?.run?.invoke()
                        null -> Unit
                    }
                }
            } else Modifier)) { content() }
    }
}

@Composable
private fun SessionRow(session: Session, open: (Session) -> Unit, change: ((Session, SessionChange) -> Unit)? = null,
    preview: Boolean = false, grouped: Boolean = false, query: String = "", place: Place? = null) {
    val arrange = change?.takeIf { session.canArrange }
    SwipeRow(
        arrange?.takeIf { session.archivable }?.let { act -> SwipeAction(ARCHIVE, Icons.Rounded.Archive) { act(session, SessionChange.Archive) } },
        arrange?.let { act -> SwipeAction(session.pinLabel, Icons.Rounded.PushPin) { act(session, SessionChange.Pin) } },
    ) {
        Column {
            SessionRowContent(session, open, arrange, preview, grouped, query.trim(), place)
            if (!preview) session.steps?.let {
                Box(Modifier.padding(start = 52.dp, bottom = 8.dp)) { StepLine(it) }
            }
        }
    }
}

@Composable
private fun SessionRowContent(session: Session, open: (Session) -> Unit, arrange: ((Session, SessionChange) -> Unit)?,
    preview: Boolean, grouped: Boolean, query: String, place: Place?) {
    val follow = LocalSessionFollows.current?.action(session)
    val menu = remember(session.key, session.host) { mutableStateOf(false) }.takeIf { follow != null || arrange != null }
    val colors = MaterialTheme.colorScheme
    val (icon, label) = when (session.status) {
        "waiting" -> Icons.Rounded.FrontHand to "Needs you"
        "failed" -> Icons.Rounded.ErrorOutline to "Turn failed"
        "unavailable" -> Icons.Rounded.CloudOff to "Status unavailable"
        "working" -> Icons.Rounded.PendingActions to "Working"
        "finished" -> Icons.Rounded.Check to "Finished"
        else -> Icons.Rounded.ChatBubbleOutline to "Chat"
    }
    Row(Modifier.fillMaxWidth().sessionClicks({ open(session) }, menu).padding(vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        val waiting = session.group == Filter.Waiting
        Icon(icon, label.takeIf { session.reason == null }, Modifier.background(if (waiting) colors.tertiaryContainer else colors.surfaceContainer, CircleShape).padding(10.dp).size(20.dp),
            if (waiting) colors.onTertiaryContainer else colors.primary)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Text(previewText(session.title), style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
            val reason = session.reason.takeUnless { grouped && (session.unseen || session.status == "working" && session.mode != "plan") }
            if (reason != null) Text(reason, color = if (waiting) colors.onSurface else colors.onSurfaceVariant,
                style = MaterialTheme.typography.labelLarge)
            val context = session.contextLabel(LocalSpaces.current)
            if (context.isNotEmpty()) Text(context, color = colors.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            val match = if (query.isBlank() || session.title.contains(query, true) || context.contains(query, true)) null
                else (session.searchFields + listOfNotNull(place?.title, place?.root, place?.machine)).firstOrNull { it.contains(query, true) }
            if (match != null) {
                val value = if (match == session.preview) previewText(match).text.takeIf { it.contains(query, true) } ?: match else match
                val at = value.indexOf(query, ignoreCase = true)
                val start = (at - MATCH_CONTEXT).coerceAtLeast(0).let { if (value[it].isLowSurrogate()) it + 1 else it }
                Text(buildAnnotatedString {
                    if (start > 0) append("…")
                    val offset = length + at - start
                    append(value.substring(start))
                    addStyle(SpanStyle(background = colors.primaryContainer, color = colors.onPrimaryContainer), offset, offset + query.length)
                }, style = MaterialTheme.typography.bodySmall, maxLines = 2, overflow = TextOverflow.Ellipsis)
            } else if (!waiting && !session.unseen && session.key in LocalDrafts.current) {
                Text("Draft", style = MaterialTheme.typography.labelLarge, color = colors.primary)
            } else if ((preview || session.unseen) && !waiting && session.hasReply && session.preview != session.title) {
                Text(previewText(session.preview), style = MaterialTheme.typography.bodySmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
        }
        SilenceIcon(session)
        if (session.pinned) Icon(Icons.Rounded.PushPin, "Pinned", Modifier.size(18.dp), tint = colors.primary)
        Column(horizontalAlignment = Alignment.End) {
            if (arrange == null) Timestamp(session)
            if (menu != null) SessionActions(session, menu, follow, arrange)
        }
    }
}

private val Session.searchFields get() = listOf(title, preview, project, node, machine, cwd)

private fun Session.matches(query: String) = query.isBlank() || searchFields
    .any { it.contains(query.trim(), ignoreCase = true) }

internal fun otherSessions(sessions: List<Session>, current: String, query: String) = sessions
    .filter { it.key != current && it.matches(query) }.distinctBy { it.key }
    .sortedWith(sessionOrder)

private val sessionOrder = compareByDescending<Session> { it.group == Filter.Waiting }
    .thenComparator { a, b -> if (a.group == Filter.Waiting) attentionOrder.compare(a, b) else 0 }
    .thenByDescending { it.pinned }.thenBy { it.pinOrder ?: Long.MAX_VALUE }.thenByDescending { it.updated }

@Composable
private fun SessionSearch(query: String, placeholder: String, change: (String) -> Unit) {
    OutlinedTextField(query, change, Modifier.fillMaxWidth(), shape = CircleShape, singleLine = true,
        placeholder = { Text(placeholder) }, leadingIcon = { Icon(Icons.Rounded.Search, null) },
        trailingIcon = { if (query.isNotEmpty()) IconButton({ change("") }) { Icon(Icons.Rounded.Close, "Clear search") } })
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SessionSwitcher(sessions: List<Session>, current: String, dismiss: () -> Unit, open: (Session) -> Unit) {
    var query by remember { mutableStateOf("") }
    val visible = remember(sessions, current, query) { otherSessions(sessions, current, query) }
    ModalBottomSheet(onDismissRequest = dismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        Column(Modifier.padding(horizontal = 20.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Switch session", Modifier.weight(1f).semantics { heading() }, style = MaterialTheme.typography.titleLarge)
                IconButton(dismiss) { Icon(Icons.Rounded.Close, "Close session list") }
            }
            SessionSearch(query, "Search sessions") { query = it }
            LazyColumn(contentPadding = PaddingValues(vertical = 12.dp)) {
                if (visible.isEmpty()) item { Text("No matching sessions", Modifier.padding(vertical = 20.dp)) }
                items(visible, key = { it.key }) { SessionRow(it, open, preview = true, query = query) }
            }
        }
    }
}

@Composable
internal fun Workspace(sessions: List<Session>, filter: Filter, changeFilter: (Filter) -> Unit, open: (Session) -> Unit,
    change: ((Session, SessionChange) -> Unit)? = null, archived: (() -> Unit)? = null,
    project: String? = null, select: (String?) -> Unit = {}, refresh: Int = 0, files: ((Place) -> Unit)? = null,
    initialProjects: Boolean = false, board: ((Place) -> Unit)? = null,
    refreshing: Boolean = false, pull: () -> Unit = {}, load: suspend () -> Catalog = { Catalog(emptyList()) }) {
    var query by rememberSaveable { mutableStateOf("") }
    var projects by rememberSaveable { mutableStateOf(initialProjects) }
    var catalog by remember { mutableStateOf<Catalog?>(null) }
    var loading by remember { mutableStateOf(false) }
    LaunchedEffect(refresh) {
        loading = true
        catalog = try {
            load()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            Catalog(catalog?.places.orEmpty(), incomplete = true)
        }
        loading = false
    }
    val selected = catalog?.places?.find { it.key == project }
    val locations = remember(sessions, catalog) { sessions.associate { it.key to catalog?.forSession(it) } }
    val matches = remember(sessions, query, project, locations) {
        sessions.filter { (project == null || locations[it.key]?.key == project) &&
            (locations[it.key]?.matches(query) == true || it.matches(query)) }
            .sortedWith(sessionOrder)
    }
    val visible = remember(matches, filter) { if (filter == Filter.All) matches else matches.filter { it.group == filter } }
    RefreshableList(refreshing || (loading && catalog != null), pull, PaddingValues(start = 20.dp, end = 20.dp, bottom = 108.dp)) {
        item("search") {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Box(Modifier.weight(1f)) { Heading(selected?.title ?: if (projects) "Projects" else "Sessions") }
                if (archived != null) TextButton(archived) { Text("Archived") }
            }
            SessionSearch(query, "Search this workspace") { query = it }
            Row(Modifier.horizontalScroll(rememberScrollState()).padding(vertical = 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                FilterChip(projects, { projects = !projects; select(null); changeFilter(Filter.All) },
                    label = { Text("Projects") }, leadingIcon = { Icon(Icons.Rounded.FolderOpen, null, Modifier.size(18.dp)) })
                Filter.entries.forEach { group ->
                    FilterChip(!projects && group == filter, { projects = false; changeFilter(group) }, { Text(group.label) })
                }
            }
            if (project != null) {
                selected?.let { Text("${it.machine} · ${it.root}", style = MaterialTheme.typography.bodyMedium) }
                if (selected == null && catalog != null) Text("This checkout is no longer available.")
                FlowRow {
                    TextButton({ select(null); query = ""; changeFilter(Filter.All) }) { Text("All projects") }
                    if (selected != null && board != null) TextButton({ board(selected) }) {
                        Icon(Icons.Rounded.ViewKanban, null, Modifier.size(18.dp))
                        Text("Board", Modifier.padding(start = 8.dp))
                    }
                    if (selected != null && selected.project.isNotBlank() && files != null) TextButton({ files(selected) }) {
                        Icon(Icons.Rounded.FolderOpen, null, Modifier.size(18.dp))
                        Text("Files", Modifier.padding(start = 8.dp))
                    }
                }
            }
        }
        if (projects) {
            val places = catalog?.places.orEmpty().filter { it.matches(query) }
            val counts = locations.values.groupingBy { it?.key }.eachCount()
            if (catalog?.incomplete == true) item { Text("Some projects couldn’t load. Refresh to try again.") }
            if (catalog == null) item { Text("Finding projects…") }
            else if (places.isEmpty()) item { Text("No matching projects") }
            items(places, key = { it.key }) { place ->
                PlaceRow(place, counts[place.key] ?: 0) {
                    select(place.key)
                    query = ""
                    projects = false
                }
            }
        } else if (visible.isEmpty()) item {
            if (matches.isNotEmpty()) {
                val count = if (matches.size == 1) "1 match" else "${matches.size} matches"
                TextButton({ changeFilter(Filter.All) }) { Text("Show $count across all statuses") }
            } else Text("No matching sessions", color = MaterialTheme.colorScheme.onSurfaceVariant)
        } else items(visible, key = { it.key }) { SessionRow(it, open, change, query = query, place = locations[it.key]) }
    }
}
