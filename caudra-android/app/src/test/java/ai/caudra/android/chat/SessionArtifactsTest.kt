package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

private val FIRST = "a".repeat(64)
private val SECOND = "b".repeat(64)
private val THIRD = "c".repeat(64)
private val FOURTH = "d".repeat(64)
private const val REPORT = "Build report"
private const val NOTES = "Release notes"
private const val BOOK = "/project/budget.xlsx"
private const val FLOW = "/project/flow.excalidraw"
private const val TABLE = "/project/chart.csv"

private fun output(kind: String, fields: JSONObject) = JSONObject().put(kind, fields)
private fun media(hash: String) = JSONObject().put("sha256", hash).put("bytes", 1)
private fun source(hash: String) = media(hash).put("type", "media").put("media_type", "image/png")

private fun page(hash: String, title: String? = REPORT, display: String? = null) =
    output("HtmlRender", JSONObject().put("title", title ?: JSONObject.NULL).putOpt("display", display).put("media", media(hash)).put("bytes", 1))

private fun svg(hash: String, title: String? = REPORT, display: String? = null) =
    output("SvgRender", JSONObject().put("title", title ?: JSONObject.NULL).putOpt("display", display).put("media", media(hash)).put("bytes", 1)
        .put("view_box", JSONArray("[0,0,20,10]")))

private fun saved(generated: Boolean, path: String = "/project/a.png") =
    output("SavedImage", JSONObject().put("path", path).put("text", "A").put("media", media(FIRST)).put("generated", if (generated) JSONObject() else null))

private fun version(kind: String, path: String, hash: String, action: String) =
    output(kind, JSONObject().put("action", action).put("path", path).put("media", media(hash)).put("text", ""))

private fun looked(hash: String = FIRST) = output("Image", JSONObject().put("source", source(hash)).put("text", "Screenshot"))
private fun written(path: String) = output("WriteCode", JSONObject().put("path", path).put("lines", JSONArray()))
private fun read(path: String) = output("ReadCode", JSONObject().put("path", path).put("lines", JSONArray()))
private fun compiled(vararg paths: String) = output("Typst", JSONObject().put("path", "/project/report.typ").put("written", JSONArray(paths.toList())))

private fun batch(vararg outputs: JSONObject) =
    output("Batch", JSONObject().put("entries", JSONArray(outputs.map { JSONObject().put("tool", "code").put("output", it) })))

private fun snippet(vararg outputs: JSONObject) =
    output("Code", JSONObject().put("calls", JSONArray(outputs.map { JSONObject().put("hosted", JSONObject().put("output", it)) })))

private fun update(id: String) = JSONObject().put("sessionUpdate", "tool_call_update").put("toolCallId", id).put("status", "completed")

private fun call(output: JSONObject) = ToolCall("tool:${output.hashCode()}", "Tool", "other", ToolStatus.Done, media = toolMedia(output, null))

private fun attached(hash: String) = Message("user:1", Role.User, "", SentContent("", listOf(SentFile(FileKind.Image, media = ToolImage.Stored(hash, 1))), false))

private fun artifacts(vararg outputs: JSONObject) = sessionArtifacts(outputs.map(::call))

private fun List<SessionArtifact>.hashes() = map { artifact -> artifact.id to artifact.versions.map { it.hash } }

class SessionArtifactsTest {
    @Test fun rolesFollowWhatEachOutputDidAlsoInsideBatchesAndSnippets() {
        val roles = listOf(
            page(FIRST) to MediaRole.Result,
            page(FIRST, display = "artifact") to MediaRole.Result,
            page(FIRST, display = "inline") to MediaRole.Made,
            svg(FIRST, display = "artifact") to MediaRole.Result,
            svg(FIRST) to MediaRole.Made,
            saved(generated = true) to MediaRole.Result,
            saved(generated = false) to MediaRole.Made,
            version("Sheet", BOOK, FIRST, "create") to MediaRole.Result,
            version("Sheet", BOOK, FIRST, "set") to MediaRole.Made,
            version("Sheet", BOOK, FIRST, "open") to MediaRole.Viewed,
            version("Sheet", BOOK, FIRST, "read") to MediaRole.Viewed,
            version("Drawing", FLOW, FIRST, "create") to MediaRole.Result,
            version("Drawing", FLOW, FIRST, "add") to MediaRole.Made,
            version("Drawing", FLOW, FIRST, "read") to MediaRole.Viewed,
            written("/project/notes.md") to MediaRole.Made,
            read("/project/AGENTS.md") to MediaRole.Viewed,
            looked() to MediaRole.Viewed,
            output("Pdf", JSONObject().put("path", "/project/paper.pdf").put("previews", JSONArray(listOf(source(FIRST))))) to MediaRole.Viewed,
            compiled("/project/report.pdf") to MediaRole.Result,
        )
        for ((output, role) in roles) for (shown in listOf(output, batch(output), snippet(output), batch(snippet(output)))) {
            assertEquals("$shown", listOf(role), artifacts(shown).map { it.role })
        }
    }

    @Test fun titledPagesWorkbooksAndDrawingsKeepTheirVersionsOldestFirst() {
        assertEquals(listOf("page:$REPORT" to listOf(FIRST, THIRD), "page:$NOTES" to listOf(SECOND)),
            artifacts(page(FIRST), page(SECOND, NOTES), page(THIRD), page(THIRD)).hashes())
        for ((kind, path) in listOf("Sheet" to BOOK, "Drawing" to FLOW)) {
            assertEquals(listOf("${kind.lowercase()}:$path" to listOf(FIRST, SECOND)),
                artifacts(version(kind, path, FIRST, "create"), version(kind, path, SECOND, "set"), version(kind, path, SECOND, "read")).hashes())
        }
    }

    @Test fun svgsPagesAndUntitledMediaStayApartWithTheLastOfAStepFirst() {
        val step = batch(snippet(svg(FIRST), svg(SECOND), svg(THIRD, null)))
        assertEquals(
            listOf("media:$FOURTH", "media:$THIRD", "svg:$REPORT", "page:$REPORT"),
            artifacts(page(FIRST), step, looked(FOURTH)).map { it.id },
        )
        assertEquals(listOf("media:$SECOND", "media:$FIRST"), artifacts(page(FIRST, null), page(SECOND, null)).map { it.id })
    }

    @Test fun aProjectFileIsOneArtifactAndKeepsItsStrongestRole() {
        for (outputs in listOf(arrayOf(written(TABLE), read(TABLE)), arrayOf(read(TABLE), written(TABLE)))) {
            val artifact = artifacts(*outputs).single()
            assertEquals(MediaRole.Made, artifact.role)
            assertEquals(MediaKind.Csv, artifact.kind)
            assertEquals("chart.csv", artifact.title)
            assertEquals(listOf(MediaView.ProjectFile(TABLE)), artifact.versions.map { it.view })
        }
        assertTrue(artifacts(written("/project/main.rs"), written("/project/Makefile")).isEmpty())
    }

    @Test fun onlyWhatTheUserShowedFirstIsAttached() {
        fun role(vararg entries: Entry) = sessionArtifacts(entries.toList()).single().role
        assertEquals(MediaRole.Viewed, role(call(looked()), attached(FIRST)))
        assertEquals(MediaRole.Attached, role(attached(FIRST), call(looked())))
        assertEquals(MediaRole.Made, role(attached(FIRST), call(saved(generated = false))))
    }

    @Test fun mediaWithoutAnAddressOrFromPageScreenshotsIsNoArtifact() {
        val inline = JSONObject().put("type", "base64").put("media_type", "image/png").put("data", "aGk=")
        val screenshot = JSONObject().put("path", "/tmp/a.png").put("text", "Saved a 10x20 screenshot of the page to /tmp/a.png")
        assertTrue(artifacts(output("Image", JSONObject().put("source", inline).put("text", "A")), output("SavedImage", screenshot)).isEmpty())
        assertTrue(artifacts(compiled("/project/page-1.png")).isEmpty())
    }

    @Test fun aLargeResultListsItsRendersAndACallItsDocuments() {
        val transcript = Transcript()
        val renders = JSONArray(listOf(JSONObject().put("path", JSONArray(listOf(0))).put("output", page(FIRST))))
        val deferred = JSONObject().put("deferred", true).put("bytes", 9).put("handle", "h").put("renders", renders)
        val documents = JSONArray(listOf(JSONObject().put("filename", "paper.pdf").put("stored", media(SECOND)).put("page_count", 2)))
        transcript.apply(update("1").put("_meta", JSONObject().put("caudra", JSONObject().put("output", deferred))))
        transcript.apply(update("2").put("_meta", JSONObject().put("caudra", JSONObject().put("documents", documents))))
        transcript.apply(update("1"))
        assertEquals(
            listOf(Triple("paper.pdf", MediaKind.Pdf, MediaRole.Viewed), Triple(REPORT, MediaKind.Page, MediaRole.Result)),
            sessionArtifacts(transcript.snapshot()).map { Triple(it.title, it.kind, it.role) },
        )
    }

    @Test fun theFilterKeepsTheGroupsShownAndTheTitlesThatHoldItsQuery() {
        val all = artifacts(read("/project/notes.md"), page(FIRST), written("/project/table.csv"))
        fun titles(query: String, vararg groups: ArtifactGroup) = all.filtered(groups.toSet(), query).map { it.title }
        assertEquals(listOf("table.csv", REPORT), titles("", ArtifactGroup.Made))
        assertEquals(listOf("table.csv", REPORT, "notes.md"), titles("", ArtifactGroup.Made, ArtifactGroup.Viewed))
        assertEquals(listOf("notes.md"), titles(" NOTES ", ArtifactGroup.Made, ArtifactGroup.Viewed))
    }
}
