package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val COMMAND = "ls -la"
private const val WORKDIR_PATH = "/repo"
private const val ZERO_WIDTH_SPACE = "\u200b"
private const val RIGHT_TO_LEFT_OVERRIDE = "\u202e"

internal fun shellCall(
    command: String = COMMAND,
    target: String = command,
    title: String = "shell",
    content: JSONArray = JSONArray(),
    extraInput: Map<String, Any> = emptyMap(),
    withTargets: Boolean = true,
): JSONObject {
    val input = JSONObject().put("command", command).put("workdir", WORKDIR_PATH)
    extraInput.forEach { (key, value) -> input.put(key, value) }
    val targets = JSONArray().put(
        JSONObject().put("target", target).put("access", "execute").put("kind", "command")
            .put("attributes", JSONObject().put("workdir", WORKDIR_PATH)),
    )
    val caudra = JSONObject().put("permissionTool", "shell")
    if (withTargets) caudra.put("permissionTargets", targets)
    return JSONObject().put("toolCallId", "c1").put("title", title).put("kind", "execute")
        .put("rawInput", input).put("content", content).put("_meta", JSONObject().put("caudra", caudra))
}

internal fun permissionParams(call: JSONObject, replaced: Boolean = false): JSONObject = JSONObject()
    .put("sessionId", "s1")
    .put("toolCall", call)
    .put(
        "options",
        JSONArray()
            .put(JSONObject().put("optionId", "once").put("name", "Allow once").put("kind", "allow_once"))
            .put(JSONObject().put("optionId", "always").put("name", "Always allow").put("kind", "allow_always"))
            .put(JSONObject().put("optionId", "no").put("name", "Deny").put("kind", "reject_once")),
    )
    .apply { if (replaced) put("_meta", JSONObject().put("caudra", JSONObject().put("replaced", true))) }

internal fun permission(call: JSONObject, replaced: Boolean = false): PermissionAsk =
    parseAsk(Inbound.Request(RpcId.Number(3), REQUEST_PERMISSION, permissionParams(call, replaced))) as PermissionAsk

private fun text(value: String) = JSONObject().put("type", "content").put("content", JSONObject().put("type", "text").put("text", value))

class AsksTest {
    @Test fun aShellCallShownWholeIsFaithful() {
        val review = permission(shellCall()).review
        assertTrue(review.faithful)
        assertEquals("Allow shell command?", review.title)
        assertEquals(PermissionAction.Command(Clipped(COMMAND, 0, false), 1, WORKDIR_PATH), review.action)
        assertTrue(review.targets.isEmpty())
        assertNull(review.input)
    }

    @Test fun anythingHiddenOrUnreadableTakesAwayEveryGrant() {
        val unfaithful = listOf(
            shellCall(command = "ls$ZERO_WIDTH_SPACE -la"),
            shellCall(target = "rm$RIGHT_TO_LEFT_OVERRIDE -rf"),
            shellCall(title = "shell$ZERO_WIDTH_SPACE"),
            shellCall(withTargets = false),
            shellCall(extraInput = mapOf("note" to "x$ZERO_WIDTH_SPACE")),
            shellCall(content = JSONArray().put(JSONObject().put("type", "terminal").put("terminalId", "t"))),
            shellCall(content = JSONArray().put(JSONObject().put("type", "diff").put("path", "a").put("newText", "b"))),
            shellCall(command = (1..61).joinToString("\n") { "echo $it" }),
            shellCall(command = "echo a\n\n\n\n\necho b"),
        )
        unfaithful.forEach { assertFalse(it.toString(), permission(it).review.faithful) }
        assertFalse(permission(shellCall(), replaced = true).review.faithful)
    }

    @Test fun otherInputNotesAndScopesShowAndStayFaithful() {
        val framed = "$COMMAND # caudra-workdir[5]=$WORKDIR_PATH # caudra-frame[5]"
        val scopes = "Permission scopes:\n[\n  \"git status\",\n  \"$framed\"\n]"
        val review = permission(shellCall(content = JSONArray().put(text(scopes)), extraInput = mapOf("timeoutSec" to 30))).review
        assertTrue(review.faithful)
        assertEquals("{\n  \"timeoutSec\": 30\n}", review.input?.shown)
        assertEquals(listOf("git status"), review.scopes.map { it.scope.shown })
        assertNull(review.notes)
    }

    @Test fun previewsCannotHideEvidence() {
        val keys = text("Keys:\n\n```\nEnter\n```")
        val image = JSONObject("""{"type":"content","content":{"type":"image","mimeType":"image/png"}}""")
        fun review(vararg blocks: JSONObject) = permission(shellCall(content = JSONArray(blocks.toList()))).review
        assertEquals("Enter", review(keys).preview?.keys)
        assertFalse(review(keys, keys).faithful)
        assertFalse(review(image).faithful)
        image.getJSONObject("content").put("data", "png")
        assertFalse(review(image, image).faithful)
        val malformed = "Keys:\n\nnot a fence\nEnter\nhidden command"
        assertEquals(malformed, review(text(malformed)).notes?.shown)
        assertFalse(permission(shellCall().put("content", "hidden")).review.faithful)
        val call = shellCall()
        call.getJSONObject("_meta").getJSONObject("caudra").put("permissionPlace", "remote$ZERO_WIDTH_SPACE")
        assertFalse(permission(call).review.faithful)
    }

    @Test fun anEditShowsItsWholeDiff() {
        val call = JSONObject().put("title", "file_edit")
            .put("rawInput", JSONObject().put("filePath", "a.txt").put("oldString", "one\ntwo\n").put("newString", "one\nthree"))
            .put("_meta", JSONObject().put("caudra", JSONObject().put("permissionTool", "file_edit").put("permissionTargets", JSONArray().put(
                JSONObject().put("target", "a.txt").put("access", "write").put("kind", "file"),
            ))))
        val review = permission(call).review
        val diff = review.action as PermissionAction.Diff
        assertTrue(review.faithful)
        assertEquals("Allow editing a file?", review.title)
        assertEquals(listOf(Change.Same, Change.Removed, Change.Added), diff.lines.shown.map { it.change })
        assertEquals(LineBreak.Removed, diff.finalLineBreak)
    }

    @Test fun permissionAnswersAreSelectionsOrCancellation() {
        val ask = permission(shellCall())
        assertEquals("once", ask.selected(ask.allowOnce!!).getJSONObject("outcome").getString("optionId"))
        assertEquals("cancelled", ask.dismissal.getJSONObject("outcome").getString("outcome"))
        assertEquals(listOf("always"), ask.lasting.map { it.id })
    }

    private fun question(vararg questions: JSONObject, meta: JSONObject? = null): QuestionAsk {
        val params = JSONObject().put("sessionId", "s1")
            .put("question", JSONObject().put("request_id", "q1").put("questions", JSONArray(questions.toList())))
        meta?.let { params.put("_meta", it) }
        return parseAsk(Inbound.Request(RpcId.Text("r"), NATIVE_QUESTION, params)) as QuestionAsk
    }

    private fun choice(vararg labels: String) = JSONObject().put("question", "Which?").put("header", "Pick")
        .put("options", JSONArray(labels.map { JSONObject().put("label", it).put("description", "") }))

    @Test fun requiredNumbersMustBeFiniteAndInRange() {
        val ask = question(choice("a", "b"), JSONObject().put("question", "How many?").put("header", "N").put("options", JSONArray())
            .put("answer", JSONObject().put("kind", "number").put("integer", true).put("maximum", 5)))
        assertTrue(ask.answerable)
        assertNull(ask.reply(listOf(QuestionDraft(listOf("a"), ""), QuestionDraft(emptyList(), ""))))
        assertNull(ask.reply(listOf(QuestionDraft(listOf("a"), ""), QuestionDraft(emptyList(), "2.5"))))
        assertNull(ask.reply(listOf(QuestionDraft(listOf("a"), ""), QuestionDraft(emptyList(), "9"))))
        assertNull(ask.reply(listOf(QuestionDraft(listOf("a"), ""), QuestionDraft(emptyList(), "-Infinity"))))
        assertNull(ask.reply(listOf(QuestionDraft(listOf("c"), ""), QuestionDraft(emptyList(), "3"))))
        assertEquals("""[["a"],["3"]]""", ask.reply(listOf(QuestionDraft(listOf("a"), ""), QuestionDraft(emptyList(), "3")))?.getString("reply"))
    }

    @Test fun optionalQuestionsKeepTheirPositionAndAllowCustomAnswers() {
        val ask = question(choice("a", "b"), choice("x", "y").put("multiple", true),
            choice().put("optional", true).put("answer", JSONObject().put("kind", "text")))
        val empty = QuestionDraft(emptyList(), "")
        val typed = QuestionDraft(listOf("x"), " another ")
        assertEquals("""[[],["x","another"],[]]""", ask.reply(listOf(empty, typed, empty))?.getString("reply"))
        assertNull(ask.reply(listOf(QuestionDraft(listOf("a"), "other"), empty, empty)))
        assertEquals(QuestionDraft(listOf("a"), ""), ask.questions.first().pick(QuestionDraft(emptyList(), "other"), "a"))
    }

    @Test fun aBooleanRequiresOneOfferedAnswer() {
        val flag = JSONObject().put("kind", "boolean")
        val ask = question(choice("Yes", "No").put("answer", flag))
        assertNull(ask.reply(listOf(QuestionDraft(emptyList(), ""))))
        assertNull(ask.reply(listOf(QuestionDraft(emptyList(), "Yes"))))
        assertEquals("""[["No"]]""", ask.reply(listOf(QuestionDraft(listOf("No"), "")))?.getString("reply"))
        assertFalse(question(choice("Yes", "Yes").put("answer", flag)).answerable)
    }

    @Test fun secretsNeverUseTheOrdinaryAnswerPath() {
        val secret = question(JSONObject().put("question", "Token?").put("header", "T").put("options", JSONArray())
            .put("answer", JSONObject().put("kind", "secret").put("name", "TOKEN")))
        assertFalse(secret.answerable)
        assertTrue(secret.canEnterSecret)
        assertNull(secret.secretReply(""))
        val reply = JSONObject(secret.secretReply("example")!!.getString("reply"))
        assertEquals("session", reply.getString("request_secret"))
        assertEquals("example", reply.getString("value"))
        assertEquals("declined", secret.dismissal.getString("reply"))
    }

    @Test fun formsThisAppCannotShowOnlyDismiss() {
        assertFalse(question(choice("a$ZERO_WIDTH_SPACE")).answerable)
        assertFalse(question(choice("a"), meta = JSONObject().put("caudra", JSONObject().put("replaced", true))).answerable)
        assertEquals("dismissed", question(choice("a")).dismissal.getString("reply"))
    }

    @Test fun elicitationsAndUnknownRequestsAreNeverAnsweredForThePerson() {
        val form = parseAsk(Inbound.Request(RpcId.Number(1), ELICITATION, JSONObject().put("message", "Form"))) as UnsupportedAsk
        assertEquals("decline", form.dismissal.getString("action"))
        assertNull(parseAsk(Inbound.Request(RpcId.Number(2), "_caudra/editor/save", JSONObject())))
    }

    private fun shellScope(command: String, workdir: String) = "$command # caudra-workdir[${workdir.length}]=$workdir # caudra-frame[${workdir.length}]"

    @Test fun aCallsTextShowsItsCommandAndDirectoryOnce() {
        assertEquals(CallText("ls", "/repo", null, emptyList()), callText("""{"command":"ls"}""", listOf(shellScope("ls", "/repo"))))
        assertEquals(CallText("ls", null, "{\n  \"timeoutSec\": 5\n}", emptyList()), callText("""{"command":"ls","timeoutSec":5}""", listOf("ls")))
        assertEquals(
            CallText("ls", "/repo", null, listOf("ls\n$WORKDIR: /repo/sub")),
            callText("""{"command":"ls","workdir":"/repo"}""", listOf(shellScope("ls", "/repo/sub"))),
        )
    }

    @Test fun aCallsTextStaysAsSentWhereTheCardCannotShowItWhole() {
        val scopes = listOf(shellScope("ls", "/repo"))
        for (input in listOf("""{"command":"ls""", """{"path":"a.txt"}""", "{\"command\":\"ls\u202e\"}", """{"command":"ls\n\n\n\n\n\n\npwd"}""")) {
            assertEquals(CallText(null, null, input, scopes), callText(input, scopes))
        }
    }
}
