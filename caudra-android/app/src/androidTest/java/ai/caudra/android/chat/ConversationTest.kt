package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import ai.caudra.android.SessionSwitcher
import ai.caudra.android.key
import ai.caudra.android.network.Session
import android.text.format.DateUtils
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.click
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasScrollAction
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performCustomAccessibilityActionWithLabel
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performScrollToKey
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeUp
import androidx.compose.ui.unit.dp
import androidx.test.platform.app.InstrumentationRegistry
import okio.Buffer
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

class ConversationTest {
    @get:Rule val ui = createComposeRule()

    @Test fun thinkingStartsOpenAndRespectsCollapseAsTextArrives() {
        val thought = mutableStateOf(Message("thought:1", Role.Thought, "Reading the tests"))
        ui.setContent { CaudraTheme {
            EntryRow(thought.value, { error("No output") }, false, {}, {}, streaming = true)
        } }
        ui.onNodeWithText("Reading the tests").assertIsDisplayed()
        ui.onNodeWithText("Thinking").performClick()
        ui.runOnIdle { thought.value = thought.value.copy(text = "Reading the tests and fixtures") }
        ui.onNodeWithText("Reading the tests and fixtures").assertDoesNotExist()
        ui.onNodeWithText("Thinking").performClick()
        ui.onNodeWithText("Reading the tests and fixtures").assertIsDisplayed()
    }

    @Test fun quietNoticesStackIntoOneRowAndOthersStandOnTheirOwn() {
        val shell = "<system-reminder>\n# Long-running shell\n\nThe build has run for ten minutes.\n</system-reminder>"
        val entries = listOf(
            Notices("notice:1", listOf(SystemNotice(shell, observation = true))),
            Notices("notice:2", listOf(SystemNotice("<system-reminder>\n# Memory updated\n\nRead it again.\n</system-reminder>", observation = true))),
            Notices("notice:3", listOf(SystemNotice("The provider is overloaded", NoticeTone.Error))),
        ).stacked()
        ui.setContent { CaudraTheme { Column { entries.forEach { EntryRow(it, { error("No output") }, true, {}, {}) } } } }
        ui.onNodeWithText("The provider is overloaded").assertIsDisplayed()
        ui.onNodeWithText("Long-running shell").assertDoesNotExist()
        ui.onNodeWithText("2 notices · Long-running shell, Memory updated").performClick()
        ui.onNodeWithText("Memory updated").assertIsDisplayed()
        ui.onNodeWithText("Long-running shell").performClick()
        ui.onNodeWithText("The build has run for ten minutes.").assertIsDisplayed()
        ui.onNodeWithText("system-reminder", substring = true).assertDoesNotExist()
    }

    @OptIn(ExperimentalTestApi::class)
    @Test fun aPromptsMenuOffersWhatTheSessionCanChange() {
        val prompt = Message("user:${MessageIds.next()}", Role.User, "Question")
        val chosen = mutableListOf<RowChange>()
        val reverted = mutableListOf<RestoreMode>()
        val reverting = mutableStateOf(false)
        ui.setContent { CaudraTheme {
            EntryRow(prompt, { error("No output") }, true, {}, {}, changes = RowChanges({ listOf(RowChange.Edit, RowChange.ForkBefore, RowChange.Revert) }) { entry, change ->
                assertEquals(prompt, entry)
                chosen += change
                reverting.value = change == RowChange.Revert
            })
            if (reverting.value) RevertDialog(prompt, canUndo = true, enabled = true, { reverted += it }) { reverting.value = false }
        } }
        fun choose(label: String) {
            ui.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.CustomActions)).performCustomAccessibilityActionWithLabel("Your message actions")
            ui.onNodeWithText(label).performClick()
        }
        choose("Fork before this prompt")
        choose("Revert…")
        ui.onNodeWithText("You can undo it until another prompt starts.", substring = true).assertIsDisplayed()
        ui.onNodeWithText("Files only").performClick()
        ui.onNodeWithText("Revert").performClick()
        ui.runOnIdle {
            assertEquals(listOf(RowChange.ForkBefore, RowChange.Revert), chosen)
            assertEquals(listOf(RestoreMode.Files), reverted)
        }
        ui.onNodeWithText("Files only").assertDoesNotExist()
    }

    @OptIn(ExperimentalTestApi::class)
    @Test fun moreShowsWhenAMessageWasWritten() {
        val old = "msg_01h455vb4pex5vsknk084sn02q"
        val rows = listOf(Message("user:${MessageIds.next()}", Role.User, "Question"), Message("agent:$old", Role.Agent, "Answer"),
            Message("agent#1", Role.Agent, "Undated"))
        val row = mutableStateOf(rows[0])
        ui.setContent { CaudraTheme { key(row.value.key) { EntryRow(row.value, { error("No output") }, true, {}, {}) } } }
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        fun open(label: String) = ui.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.CustomActions))
            .performCustomAccessibilityActionWithLabel("$label actions")
        val sent = MessageIds.createdAt(entryId(rows[0].key)!!)!!
        open("Your message")
        ui.onNodeWithText("Sent ${DateUtils.formatDateTime(context, sent, DateUtils.FORMAT_SHOW_TIME)}").assertIsDisplayed()
        ui.runOnIdle { row.value = rows[1] }
        open("Reply")
        ui.onNodeWithText("Created ", substring = true).assertIsDisplayed()
        ui.onNodeWithText("2023", substring = true).assertIsDisplayed()
        ui.runOnIdle { row.value = rows[2] }
        open("Reply")
        ui.onNodeWithText("Copy").assertIsDisplayed()
        ui.onNodeWithText("Created ", substring = true).assertDoesNotExist()
    }

    @Test fun aLongPromptShowsHowMuchWasReadUntilItStops() {
        val quick = Prefill(620, 1_000, 200, monotonicMs() + 60_000)
        val slow = quick.copy(startedAt = monotonicMs() - 2_000, perSecond = 1_234.0)
        val state = mutableStateOf(ChatState(Phase.Ready, running = true, prefill = quick))
        ui.setContent { CaudraTheme { Conversation(state.value, rememberLazyListState(), false, {}, {}, {}) { emptyList() } } }
        ui.onNodeWithText("Working…").assertIsDisplayed()
        ui.runOnIdle { state.value = state.value.copy(prefill = slow) }
        ui.onNodeWithContentDescription("Reading prompt, 50%").performClick()
        ui.onNodeWithText("620 of 1,000 tokens").assertIsDisplayed()
        ui.onNodeWithText("200 from cache").assertIsDisplayed()
        ui.onNodeWithText("About 1 s left").assertIsDisplayed()
        ui.runOnIdle { state.value = state.value.copy(stopping = true) }
        ui.onNodeWithText("200 from cache").assertDoesNotExist()
        ui.onNodeWithText("Stopping…").assertIsDisplayed()
        ui.runOnIdle { state.value = state.value.copy(stopping = false, prefill = null) }
        ui.onNodeWithText("Working…").assertIsDisplayed()
    }

    @OptIn(ExperimentalTestApi::class)
    @Test fun replyActionsQuoteAndReviewWithoutChangingTheOriginalMessage() {
        val reply = Message("a", Role.Agent, "first\nsecond\nthird")
        val notes = mutableStateOf(emptyList<PassageNote>())
        val sources = mutableStateOf<List<PassageSource>?>(null)
        var draft = "Draft"
        ui.setContent { CaudraTheme {
            EntryRow(reply, { error("No output") }, true, { draft += "\n\n$it" }, { sources.value = it })
            sources.value?.let {
                PassageSheet(it, notes.value, { notes.value = it }, {
                    draft += "\n\n" + compileReview(notes.value)
                    sources.value = null
                }, { sources.value = null })
            }
        } }
        ui.onNodeWithContentDescription("Reply actions").assertDoesNotExist()
        val actions = ui.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.CustomActions))
        actions.performCustomAccessibilityActionWithLabel("Reply actions")
        ui.onNodeWithText("Copy as Markdown").assertIsDisplayed()
        ui.onNodeWithText("Cite in composer").performClick()
        val citation = "Draft\n\n> first\n> second\n> third"
        ui.runOnIdle { assertEquals(citation, draft) }
        actions.performCustomAccessibilityActionWithLabel("Reply actions")
        ui.onNodeWithText("Review passages").performClick()
        ui.onNodeWithContentDescription("Line 3, third").performClick()
        ui.onNodeWithText("Extend selection").performClick()
        ui.onNodeWithContentDescription("Line 2, second").performClick()
        ui.onNodeWithText("Lines 2–3").assertIsDisplayed()
        ui.onNodeWithText("Add note").performClick()
        ui.onNodeWithText("Save").assertIsNotEnabled()
        ui.onNode(hasSetTextAction()).performTextInput("Explain")
        ui.onNodeWithText("Save").performClick()
        ui.onNodeWithText("Explain").performClick()
        ui.onNode(hasSetTextAction()).performTextReplacement("Explain this")
        ui.onNodeWithText("Save").performClick()
        ui.runOnIdle {
            assertEquals(citation, draft)
            assertEquals(PassageNote("Reply", "second\nthird", "Explain this", 1, 2, "a"), notes.value.single())
        }
        ui.onNodeWithText("Send to composer").performClick()
        ui.runOnIdle { assertEquals(citation + "\n\n" + compileReview(notes.value), draft) }
    }

    @Test fun standaloneReviewShowsQuotedLinesAndComments() {
        val body = compileReview(listOf(PassageNote("Tool result", "before", "Try again", 0, 0)))
        ui.setContent { CaudraTheme {
            EntryRow(Message("u", Role.User, body), { error("No output") }, true, {}, {})
        } }
        ui.onNodeWithText("Tool result").assertIsDisplayed()
        ui.onNodeWithText("before").assertIsDisplayed()
        ui.onNodeWithText("Try again").assertIsDisplayed()
        ui.onNodeWithText("<note", substring = true).assertDoesNotExist()
    }

    @Test fun switcherSearchSelectsTheRightComputerEvenWhenSessionIdsMatch() {
        val here = Session("1", "self", "Check release", "Project", "Local notes", "idle", 0, hasReply = true)
        val other = here.copy(node = "other", machine = "Studio", preview = "Remote notes")
        val selected = mutableStateOf<Session?>(null)
        ui.setContent { CaudraTheme {
            SessionSwitcher(listOf(here, other, here.copy(id = "2")), here.key, {}) { selected.value = it }
        } }
        ui.onNode(hasSetTextAction()).performTextInput("studio")
        ui.onNodeWithText("Local notes").assertDoesNotExist()
        ui.onNodeWithText("Remote notes").performClick()
        ui.runOnIdle { assertEquals(other, selected.value) }
    }

    @Test fun onlyTheLiveReplyGetsTemporaryMarkdownClosers() {
        val chat = mutableStateOf(ChatState(phase = Phase.Ready, running = true, entries = listOf(
            Message("older", Role.Agent, "Keep **literal"),
            Message("question", Role.User, "My **input"),
            Message("reply", Role.Agent, "Some **bold"),
        )))
        ui.setContent { CaudraTheme {
            Conversation(chat.value, rememberLazyListState(), false, {}, {}, {}) { error("No tool calls") }
        } }
        ui.onNodeWithText("Keep **literal").assertIsDisplayed()
        ui.onNodeWithText("My **input").assertIsDisplayed()
        ui.onNodeWithText("Some bold").assertIsDisplayed()
        ui.runOnIdle { chat.value = chat.value.copy(running = false) }
        ui.onNodeWithText("Some **bold").assertIsDisplayed()
    }

    @Test fun openingAnUnseenLongReplyDoesNotAcknowledgeTheLastLineUntilItIsRead() {
        val row = Session("s", "self", "Chat", "", "Paragraph 1", "finished", 100, hasReply = true, unseen = true)
        val reply = Message("agent:live", Role.Agent, (1..45).joinToString("\n\n") { "Paragraph $it" })
        val chat = ChatState(Phase.Ready, row.id, entries = listOf(Message("user:first", Role.User, "Explain"), reply))
        val seen = mutableListOf<Session>()
        ui.setContent { CaudraTheme {
            val list = rememberLazyListState()
            val reading = rememberReadingStart(chat, row, list, null, false)
            Box(Modifier.height(340.dp)) {
                if (reading.ready) VisibleResult(row, chat, list) { seen.add(it) }
                Conversation(chat, list, false, {}, {}, {}, marker = reading.marker) { emptyList() }
            }
        } }
        ui.onNodeWithText("Latest turn").assertIsDisplayed()
        ui.onNodeWithText(row.preview).assertIsDisplayed()
        ui.runOnIdle { assertEquals(emptyList<Session>(), seen) }
        ui.onNodeWithContentDescription("Jump to latest").performClick()
        ui.onNodeWithText("Paragraph 45").assertIsDisplayed()
        ui.runOnIdle { assertEquals(listOf(row), seen) }
    }

    @Test fun aResultArrivingWhileReadingEarlierHistoryWaitsForJumpToLatest() {
        val row = Session("s", "self", "Chat", "", "Reply 29", "finished", 100, hasReply = true, unseen = true)
        val entries = List(30) { Message("m$it", Role.Agent, "Reply $it") }
        val chat = mutableStateOf(ChatState(Phase.Ready, row.id, entries = entries.dropLast(1)))
        val seen = mutableListOf<Session>()
        ui.setContent { CaudraTheme {
            val list = rememberLazyListState()
            Box(Modifier.height(340.dp)) {
                VisibleResult(row, chat.value, list) { seen.add(it) }
                Conversation(chat.value, list, false, {}, {}, {}) { emptyList() }
            }
        } }
        ui.onNode(hasScrollAction()).performScrollToIndex(15)
        ui.runOnIdle { chat.value = chat.value.copy(entries = entries) }
        ui.onNodeWithText("1 new").assertIsDisplayed()
        ui.runOnIdle { assertEquals(emptyList<Session>(), seen) }
        ui.onNodeWithContentDescription("Jump to latest").performClick()
        ui.onNodeWithText(row.preview).assertIsDisplayed()
        ui.runOnIdle { assertEquals(listOf(row), seen) }
    }

    @Test fun draggingAwayFromALongReplyKeepsTheSameParagraphWhileItGrows() {
        fun reply(end: Int) = Message("agent:live", Role.Agent, (1..end).joinToString("\n\n") { "Paragraph $it" })
        val chat = mutableStateOf(ChatState(Phase.Ready, entries = listOf(reply(30)), running = true))
        ui.setContent { CaudraTheme {
            Box(Modifier.height(360.dp)) {
                Conversation(chat.value, rememberLazyListState(), false, {}, {}, {}) { emptyList() }
            }
        } }
        ui.onNodeWithText("Paragraph 30").assertIsDisplayed()
        val list = ui.onNode(hasScrollAction())
        list.performTouchInput {
            down(Offset(centerX, height / 5f))
            moveBy(Offset(0f, height / 3f))
        }
        val jump = ui.onNodeWithContentDescription("Jump to latest").assertIsDisplayed()
        val anchor = ui.onNodeWithText("Paragraph 24").assertIsDisplayed()
        val top = anchor.getUnclippedBoundsInRoot().top
        for (end in 31..36) {
            ui.runOnIdle { chat.value = chat.value.copy(entries = listOf(reply(end))) }
            assertEquals(top, anchor.getUnclippedBoundsInRoot().top)
        }
        list.performTouchInput {
            moveBy(Offset(0f, 20.dp.toPx()))
            advanceEventTime(200)
            up()
        }
        assertEquals(true, anchor.getUnclippedBoundsInRoot().top > top)
        ui.onNodeWithText("New text").assertIsDisplayed()
        ui.runOnIdle { chat.value = chat.value.copy(running = false) }
        ui.onNodeWithText("Finished").assertIsDisplayed()
        anchor.assertIsDisplayed()
        jump.performClick()
        ui.runOnIdle { chat.value = chat.value.copy(entries = listOf(reply(38))) }
        ui.onNodeWithText("Paragraph 38").assertIsDisplayed()
        jump.assertDoesNotExist()
    }

    @Test fun streamingToolsStayCompactAndNeverPullTheReaderOutOfHistory() {
        val older = List(40) { Message("m$it", Role.Agent, "Reply $it") }
        val draft = ToolCall("tool:1", "shell", "execute", ToolStatus.Pending, tool = "shell",
            scriptPreview = true, script = "echo start\n".repeat(32))
        val live = draft.copy(status = ToolStatus.Running, scriptPreview = false, output = "line\n".repeat(24), previewOnly = true)
        val done = live.copy(status = ToolStatus.Done, previewOnly = false)
        val chat = mutableStateOf(ChatState(Phase.Ready, entries = older + draft, running = true))
        ui.setContent { CaudraTheme {
            Box(Modifier.height(360.dp)) {
                Conversation(chat.value, rememberLazyListState(), false, {}, {}, {}) { emptyList() }
            }
        } }
        val neighbor = ui.onNodeWithText("Reply 39").assertIsDisplayed()
        val top = neighbor.getUnclippedBoundsInRoot().top
        for (call in listOf(live, done)) {
            ui.runOnIdle { chat.value = chat.value.copy(entries = older + call) }
            assertEquals(top, neighbor.getUnclippedBoundsInRoot().top)
        }
        ui.onNode(hasScrollAction()).performScrollToKey("m20")
        val anchor = ui.onNodeWithText("Reply 20").assertIsDisplayed()
        val before = anchor.getUnclippedBoundsInRoot().top
        repeat(5) { tick ->
            ui.runOnIdle { chat.value = chat.value.copy(running = tick % 2 == 0,
                entries = chat.value.entries + done.copy(key = "new:$tick")) }
            assertEquals(before, anchor.getUnclippedBoundsInRoot().top)
        }
        ui.onNodeWithContentDescription("Jump to latest").performClick()
        ui.runOnIdle { chat.value = chat.value.copy(running = false, entries = chat.value.entries + Message("answer", Role.Agent, "Finished")) }
        ui.onNodeWithText("Finished").assertIsDisplayed()
        ui.onNodeWithContentDescription("Jump to latest").assertDoesNotExist()
    }

    @Test fun loadingEarlierMessagesPreservesTheReadersPosition() {
        val recent = List(25) { Message("u$it", Role.User, "Recent $it") }
        val older = List(25) { Message("a$it", Role.User, "Earlier $it") }
        val chat = mutableStateOf(ChatState(phase = Phase.Ready, entries = recent, history = History(50, "snapshot")))
        ui.setContent { CaudraTheme {
            Box(Modifier.height(340.dp)) {
                Conversation(chat.value, rememberLazyListState(), false, {
                    chat.value = chat.value.copy(entries = older + recent, history = null)
                }, {}, {}) { error("No tool calls") }
            }
        } }
        ui.onNodeWithText("Recent 24").assertIsDisplayed()
        ui.onNode(hasScrollAction()).performScrollToKey("history:50")
        val anchor = ui.onNodeWithText("Recent 0").assertIsDisplayed()
        val before = anchor.getUnclippedBoundsInRoot().top
        ui.onNodeWithText("Load earlier messages").performClick()
        assertEquals(before, anchor.getUnclippedBoundsInRoot().top)
        ui.onNode(hasScrollAction()).performScrollToKey("a0")
        ui.onNodeWithText("Earlier 0").assertIsDisplayed()
        ui.onNodeWithText("Load earlier messages").assertDoesNotExist()
    }

    @Test fun deferredDiffLoadsOnDemandAndSwitchesSides() {
        var calls = 0
        val ref = OutputRef("call", "handle", 320000)
        val output = """{"Diff":{"path":"demo","before":"Old contents","after":"Saved contents"}}"""
        ui.setContent { CaudraTheme {
            OutputReader("demo", ref) {
                calls++
                outputSections(Buffer().writeUtf8(output))
            }
        } }
        ui.runOnIdle { assertEquals(0, calls) }
        ui.onNodeWithText("Open output", substring = true).performClick()
        ui.onNodeWithText("Old contents").assertIsDisplayed()
        ui.onNodeWithText("After").performClick()
        ui.onNodeWithText("Saved contents").assertIsDisplayed()
        ui.onNodeWithContentDescription("Close output").performClick()
        ui.onNodeWithText("Saved contents").assertDoesNotExist()
        assertEquals(1, calls)
    }

    @Test fun attachedTextCanBeReviewedAndRemoved() {
        val file = Attachment("notes", "notes.txt", "text/plain", "Preview this file", 17)
        val files = mutableStateOf(listOf(file))
        ui.setContent { CaudraTheme { AttachmentStrip(files.value) { files.value -= it } } }
        ui.onNodeWithText(file.name).performClick()
        ui.onNodeWithText(file.data).assertIsDisplayed()
        ui.onNodeWithText("Close").performClick()
        ui.onNodeWithContentDescription("Remove notes.txt").performClick()
        ui.onNodeWithText(file.name).assertDoesNotExist()
    }

    @Test fun incognitoReviewBindsScrollToCurrentEvidence() {
        val ask = mutableStateOf(PrivatePermission("read", "file_read", "first.txt"))
        val decisions = mutableListOf<Pair<Boolean, Boolean>>()
        ui.setContent { CaudraTheme {
            Box(Modifier.height(480.dp)) {
                PrivateReview(ask.value, "/project", {}) { allow, seen -> decisions += allow to seen }
            }
        } }
        ui.onNodeWithText("Allow once").assertIsEnabled()
        ui.runOnIdle { ask.value = PrivatePermission("read", "file_read", "another path\n".repeat(32)) }
        ui.onNodeWithText("Scroll to review the full request").assertIsNotEnabled()
        ui.onNodeWithText("Deny").assertIsDisplayed()
        repeat(5) { ui.onNode(hasScrollAction()).performTouchInput { swipeUp() } }
        ui.onNodeWithText("Allow once").performClick()
        ui.runOnIdle { ask.value = PrivatePermission("read", "file_read", "bad\u202epath") }
        ui.onNodeWithText("Allow once").assertDoesNotExist()
        ui.onNodeWithText("Deny").performClick()
        assertEquals(listOf(true, false), decisions.map { it.first })
        assertEquals(true, decisions.first().second)
    }

    @Test fun streamingCodeAndLinkReviewStayNative() {
        val url = "https://example.org/notes"
        val source = mutableStateOf("[Read notes]($url)\n\n```kotlin\nval answer =")
        ui.setContent { CaudraTheme { Markdown(source.value) } }
        ui.onNodeWithText("val answer =").assertIsDisplayed()
        ui.runOnIdle { source.value += " 42\n```" }
        ui.onNodeWithText("val answer = 42").assertIsDisplayed()
        ui.onNodeWithText("Copy code").assertIsDisplayed()
        ui.onNodeWithText("Read notes").performTouchInput { click() }
        ui.onNodeWithText(url).assertIsDisplayed()
        ui.onNodeWithText("Cancel").performClick()
        ui.onNodeWithText(url).assertDoesNotExist()
    }
}
