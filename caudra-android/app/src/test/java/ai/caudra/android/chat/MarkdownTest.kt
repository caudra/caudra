package ai.caudra.android.chat

import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

private const val URL = "https://example.org:8443/path%20here"
private const val MAX_SPANS = 512

private fun paragraph(text: String) = Block.Paragraph(listOf(Span(text)))

private fun inline(markdown: String) = (parseMarkdown(markdown).single() as Block.Paragraph).spans

class MarkdownTest {
    @Test fun previewsFlattenBlocksWithoutCarryingLinkTargets() {
        val source = "## Status\n\n> *Ready*\n\n- [x] [Build]($URL)\n- ~~Skip~~\n\n| File |\n| --- |\n| `a.kt` |"
        val spans = previewSpans(source)
        assertEquals("Status · Ready · Done: Build • Skip · File · a.kt", spans.joinToString("") { it.text })
        assertTrue(spans.all { it.target == null })
        assertTrue(Span("Status", Marks.Bold) in spans)
        assertTrue(Span("Ready", Marks.Italic) in spans)
        assertTrue(Span("Skip", Marks.Strike) in spans)
        assertTrue(Span("a.kt", Marks.Code) in spans)
    }

    @Test fun previewsKeepCodeLiteralAndHandleCutLinksAndSurrogatePairs() {
        assertEquals(listOf(Span("**literal**", Marks.Code)), previewSpans("```sh\n**literal**\n```"))
        assertEquals(listOf(Span("Read the guide")), previewSpans("Read the [guide]($URL…"))
        assertEquals(listOf(Span("…")), previewSpans("[]($URL)"))
        val prefix = "a".repeat(PREVIEW_SOURCE_CHARS - 1)
        assertEquals(listOf(Span("$prefix…")), previewSpans("$prefix\uD834\uDD1E"))
    }

    @Test fun mermaidUsesCompleteLinesUntilTheClosingFenceEvenWhileProseStreams() {
        val source = "flowchart LR\n A --> B"
        val open = "```mermaid\n$source"
        fun first(text: String) = parseMarkdown(streamingText(text)).first() as Block.Code
        assertTrue(first(open).openDiagram)
        assertEquals("", settledLines(first(open).text))
        assertEquals(source, settledLines(first("$open\n").text))
        assertEquals(source, settledLines(first("$open\n B --").text))
        val closed = "$open\n B --> C\n```"
        assertEquals(Block.Code("mermaid", "$source\n B --> C"), first(closed))
        assertEquals(first(closed), first("$closed\n\nMore text"))
    }

    @Test fun headingsNestedListsQuotesAndRulesKeepTheirStructure() {
        val source = "## Steps\r\n3. first\r\n   - **next**\r\n> note\r\n\r\n---\r\n\r\n#not a heading\r\nlast line"
        assertEquals(
            listOf(
                Block.Heading(listOf(Span("Steps")), 2),
                Block.Items(true, 3, listOf(MarkdownItem(null, listOf(
                    paragraph("first"),
                    Block.Items(false, 1, listOf(MarkdownItem(null, listOf(Block.Paragraph(listOf(Span("next", Marks.Bold))))))),
                )))),
                Block.Quote(listOf(paragraph("note"))),
                Block.Rule,
                paragraph("#not a heading\nlast line"),
            ),
            parseMarkdown(source),
        )
    }

    @Test fun fencesKeepWhitespaceLanguageAndOnlyCloseWithAMatchingRun() {
        val body = "  val x = `name`  \n\n```\n~~~~\n```` not a closer"
        val partial = "````kotlin title\n$body"
        val code = Block.Code("kotlin", body)
        assertEquals(listOf(code), parseMarkdown(partial))
        assertEquals(listOf(code, paragraph("after")), parseMarkdown("$partial\n`````  \nafter"))
        assertEquals(listOf(Block.Code("", "# literal")), parseMarkdown("~~~\n# literal\n"))
        assertEquals(listOf(Block.Code("", "")), parseMarkdown("```\n```"))
        assertEquals(listOf(paragraph("Text"), Block.Code("", "indented")), parseMarkdown("Text\n\n    indented"))
    }

    @Test fun emphasisStrikethroughAndCodeLeaveIdentifiersAndUnfinishedMarkersAlone() {
        assertEquals(
            listOf(
                Span("file_name_here "), Span("bold", Marks.Bold), Span(" "), Span("note", Marks.Italic), Span(" "),
                Span("old", Marks.Strike), Span(" "), Span("one", Marks.Strike), Span(" "), Span("**literal**", Marks.Code),
                Span(" "), Span("both", Marks.Bold + Marks.Italic), Span(" **partial"),
            ),
            inline("file_name_here __bold__ *note* ~~old~~ ~one~ `**literal**` ***both*** **partial"),
        )
        assertEquals(listOf(Span("cost = 2 * 3 * 4; a*b")), inline("cost = 2 * 3 * 4; a*b"))
        assertEquals(listOf(Span("<b>raw</b> & "), Span("<i>", Marks.Code)), inline("<b>raw</b> &amp; `<i>`"))
        assertEquals(listOf(paragraph("<div>\nhi\n</div>")), parseMarkdown("<div>\nhi\n</div>"))
    }

    @Test fun linksAutolinksAndImagesKeepTheExactDestinationForReview() {
        assertEquals(listOf(Span("label", target = Target.Web(URL))), inline("[label]($URL)"))
        assertEquals(listOf(Span(URL, target = Target.Web(URL))), inline("<$URL>"))
        assertEquals(
            listOf(Span("see "), Span("https://example.org/docs", target = Target.Web("https://example.org/docs")), Span(" now")),
            inline("see https://example.org/docs now"),
        )
        assertEquals(listOf(Span("www.example.org", target = Target.Web("http://www.example.org"))), inline("www.example.org"))
        assertEquals(listOf(Span("[label]($URL)", Marks.Code)), inline("`[label]($URL)`"))
        assertEquals(listOf(Span("bold link", Marks.Bold, Target.Web(URL))), inline("**[bold link]($URL)**"))
        assertEquals(listOf(Span("Image: chart", target = Target.Web(URL))), inline("![chart]($URL)"))
        assertEquals(listOf(Span("Image", target = Target.Web(URL))), inline("![]($URL)"))
        assertEquals(listOf(Span("Image: chart", target = Target.Picture("../chart.png"))), inline("![chart](../chart.png)"))
        assertEquals(listOf(Span("chart")), inline("![chart](file:///chart.png)"))
        assertEquals(listOf(Span("Image: badge", target = Target.Web("https://example.org/"))), inline("[![badge]($URL)](https://example.org/)"))
        assertEquals(listOf(Span("docs", target = Target.Web(URL))), inline("[docs][site]\n\n[site]: $URL"))
    }

    @Test fun markdownImagesResolveInsideTheSessionCheckoutOnly() {
        val source = requireNotNull(localImageSource("../images/a+b%20c.png?raw=1#bottom"))
        assertEquals("images/a+b c.png", imagePath(source, "/project", "/project/docs"))
        assertEquals("images/a+b c.png", imagePath(source, "C:\\work", "C:\\work\\docs"))
        assertEquals(null, imagePath(source, "/project", "/project"))
        assertEquals(null, imagePath("/project-other/chat.png", "/project", "/project"))
        assertEquals(null, imagePath("/project/chat.png", "/project", "/another"))
        assertEquals(null, imagePath(".git/chart.png", "/project", "/project"))
        assertEquals(null, imagePath(requireNotNull(localImageSource("%2E%2E/secret.png")), "/project", "/project"))
        for (src in listOf("//host/img.png", "https://example.org/a.png?x", "file:///a.png", "a%00b.png", "img.svg", "img%ZZ.png", "x%5Cy.png")) {
            assertEquals(src, null, localImageSource(src))
        }
    }

    @Test fun unsafeOrUnsupportedLinksShowOnlyTheirInertLabel() {
        for (target in listOf(
            "javascript:alert(1)", "mailto:me@example.org", "file:///etc/hosts", "src/chat.kt:3", "//example.org",
            "https:example.org", "https://user:pass@example.org/", "https://example.org:99999/",
            "https://example.org/#code=private", "https://example.org/?ticket=private", "https://example.org/remote-media/ticket",
            "https://example.org/\u202efoo", "https://example.org/%0a", "https://example.org\\@other.example/",
        )) {
            assertEquals(target, listOf(Span("See link")), inline("See [link]($target)"))
        }
        assertEquals(listOf(Span("a\u200bb")), inline("[a\u200bb]($URL)"))
        assertEquals(listOf(Span("me@example.org")), inline("me@example.org"))
    }

    @Test fun tablesKeepAlignmentEscapedPipesAndAColumnForEveryHeaderCell() {
        val table = "| Left | Center | Right |\n| :--- | :---: | ---: |\n| a \\| b | **b** |\n| 1 | 2 | 3 | 4 |"
        assertEquals(
            listOf(
                Block.Table(
                    listOf(Align.Start, Align.Center, Align.End),
                    listOf(listOf(Span("Left")), listOf(Span("Center")), listOf(Span("Right"))),
                    listOf(
                        listOf(listOf(Span("a | b")), listOf(Span("b", Marks.Bold)), emptyList()),
                        listOf(listOf(Span("1")), listOf(Span("2")), listOf(Span("3"))),
                    ),
                ),
            ),
            parseMarkdown(table),
        )
        assertEquals(listOf(paragraph("| a | b |\n| --- |")), parseMarkdown("| a | b |\n| --- |"))
    }

    @Test fun taskItemsCarryTheirStateAndCancelledItemsStrikeTheirText() {
        val source = "- [ ] open\n- [x] done\n- [o] doing\n- [/] also\n- [-] dropped **now**\n- plain [x]"
        assertEquals(
            listOf(
                Block.Items(false, 1, listOf(
                    MarkdownItem(Task.Open, listOf(paragraph("open"))),
                    MarkdownItem(Task.Done, listOf(paragraph("done"))),
                    MarkdownItem(Task.Doing, listOf(paragraph("doing"))),
                    MarkdownItem(Task.Doing, listOf(paragraph("also"))),
                    MarkdownItem(Task.Cancelled, listOf(Block.Paragraph(listOf(Span("dropped ", Marks.Strike), Span("now", Marks.Bold + Marks.Strike))))),
                    MarkdownItem(null, listOf(paragraph("plain [x]"))),
                )),
            ),
            parseMarkdown(source),
        )
    }

    @Test fun footnotesAreNumberedByFirstReferenceAndListedOnce() {
        val note = Marks.Note
        assertEquals(
            listOf(
                Block.Paragraph(listOf(Span("Claim"), Span("[1]", note, Target.Note(1)), Span(" and"), Span("[2]", note, Target.Note(2)), Span("."))),
                Block.Note(1, listOf(Block.Paragraph(listOf(Span("Second"), Span("[2]", note, Target.Note(2)), Span("."))))),
                Block.Note(2, listOf(paragraph("First."))),
            ),
            parseMarkdown("Claim[^b] and[^A].\n\n[^a]: First.\n\n[^b]: Second[^a].\n\n[^unused]: Never."),
        )
    }

    @Test fun pageBoundariesPreserveCodePointsAndExpandingRestoresTheWholeSource() {
        val long = "a".repeat(SHOWN_CHARS - 1) + "\ud834\udd1eend"
        assertEquals(SHOWN_CHARS - 1, markdownPage(long, 1).length)
        assertEquals(long, markdownPage(long, 2))
        val lines = "x\r\n".repeat(SHOWN_LINES) + "last"
        assertEquals(SHOWN_LINES, markdownPage(lines, 1).lines().size)
        assertEquals(lines, markdownPage(lines, 2))
    }

    @Test fun aSparseTableCannotExpandIntoThousandsOfEmptyCells() {
        val source = "| name".repeat(64) + "|\n" + "| ---".repeat(64) + "|\n" + "| value |\n".repeat(64)
        assertEquals(listOf(paragraph(source)), parseMarkdown(source))
    }

    @Test fun excessiveMarkupFallsBackToPlainTextWithoutDroppingTheTail() {
        val parts = inline("*a* ".repeat(2_000) + "[".repeat(20_000) + "end")
        assertTrue(parts.size <= MAX_SPANS)
        assertEquals("a ".repeat(2_000) + "[".repeat(20_000) + "end", parts.joinToString("") { it.text })
        assertEquals(Marks.None, parts.last().marks)
        val nested = parseMarkdown(">".repeat(200) + " deep")
        assertTrue(nested.isNotEmpty())
    }
}

class MarkdownStreamTest {
    @Test fun unfinishedInlineMarkersCloseWhileStreaming() {
        assertEquals("Some **bold te**", streamingText("Some **bold te"))
        assertEquals("Use `code`", streamingText("Use `code"))
        assertEquals("~~old~~", streamingText("~~old"))
        assertEquals("***both***", streamingText("***both"))
        assertEquals("_note_", streamingText("_note"))
        assertEquals("**Note:**", streamingText("**Note:**"))
        assertEquals("hello ", streamingText("hello *"))
        assertEquals("a ", streamingText("a **"))
        assertEquals("Use ", streamingText("Use `"))
        assertEquals(listOf(Span("Some "), Span("bold te", Marks.Bold)), inline(streamingText("Some **bold te")))
        assertEquals(listOf(Span("Some **bold te")), inline("Some **bold te"))
    }

    @Test fun textThatIsNotMarkupStaysAsWritten() {
        for (text in listOf("snake_case_name", "2 * 3 = 6", "a*b", "~5 min", "**done**", "- a **b\n- c", "C:\\path\\*", "[x", "- [ ] task")) {
            assertEquals(text, text, streamingText(text))
        }
    }

    @Test fun halfWrittenLinksAndImagesShowOnlyTheirLabel() {
        assertEquals("see docs", streamingText("see [docs](https://exa"))
        assertEquals("see **docs**", streamingText("see [**docs](https://exa"))
        assertEquals("chart", streamingText("![chart](../ch"))
        assertEquals("Hello wor", streamingText("Hello [wor"))
        assertEquals("see ", streamingText("see ["))
        assertEquals(listOf(Span("see docs")), inline(streamingText("see [docs](https://example.org/do")))
        assertEquals(listOf(Span("see "), Span("docs", target = Target.Web(URL))), inline(streamingText("see [docs]($URL)")))
    }

    @Test fun openFencesAndSetextUnderlinesWait() {
        val fence = "```kotlin\nval x = **"
        assertEquals(fence, streamingText(fence))
        assertEquals(listOf(Block.Code("kotlin", "val x = **")), parseMarkdown(streamingText(fence)))
        assertEquals("```\ncode\n```\n**bo**", streamingText("```\ncode\n```\n**bo"))
        assertEquals("Intro\n", streamingText("Intro\n-"))
        assertEquals(listOf(paragraph("Intro")), parseMarkdown(streamingText("Intro\n- ")))
        assertEquals("Intro\n- item", streamingText("Intro\n- item"))
    }

    @Test fun unfinishedTablesRenderAsTablesWhileStreaming() {
        assertEquals("| a | b\n| --- | --- |", streamingText("| a | b"))
        assertEquals("| a | b |\n| --- | --- |", streamingText("| a | b |\n"))
        assertEquals("| a | b |\n| :--- | --- |", streamingText("| a | b |\n|:-"))
        assertEquals("| a | b |\n| --- | ---: |\n| 1 | **2**", streamingText("| a | b |\n| --- | ---: |\n| 1 | **2"))
        assertEquals("| a | b |\n| --- | --- |\n| 1 | 2 |", streamingText("| a | b |\n| 1 | 2 |"))
        assertEquals(
            listOf(Block.Table(listOf(Align.Start, Align.Start), listOf(listOf(Span("Name")), listOf(Span("Value"))), emptyList())),
            parseMarkdown(streamingText("| Name | Value")),
        )
        assertEquals(
            listOf(Block.Table(listOf(Align.Start, Align.End), listOf(listOf(Span("a")), listOf(Span("b"))), listOf(listOf(listOf(Span("1")), listOf(Span("2", Marks.Bold)))))),
            parseMarkdown(streamingText("| a | b |\n| --- | ---: |\n| 1 | **2")),
        )
        assertEquals("Intro\n\n| a |\n\n", streamingText("Intro\n\n| a |\n\n"))
    }

    @Test fun chunksSplitAtSettledBlocksAndKeepFencesAndListsWhole() {
        assertEquals(
            listOf("intro\n\n", "```\na\n\nb\n```\n\n- one\n\n- two\n\n", "end"),
            markdownChunks("intro\n\n```\na\n\nb\n```\n\n- one\n\n- two\n\nend"),
        )
        assertEquals(listOf("a\n\n1"), markdownChunks("a\n\n1"))
        assertEquals(listOf("a\n\n", "b\n"), markdownChunks("a\n\nb\n"))
        val defined = "a\n\n[site]: $URL\n\nsee [docs][site]"
        assertEquals(listOf(defined), markdownChunks(defined))
        assertEquals(listOf("```\n[x]: y\n```\n\n", "b"), markdownChunks("```\n[x]: y\n```\n\nb"))
    }

    @Test fun streamingReusesSettledChunksAndRestartsWhenTheTextIsReplaced() {
        val chunks = MarkdownChunks()
        val first = chunks.split("one\n\ntwo")
        val grown = chunks.split("one\n\ntwo more\n\nthree")
        assertSame(first[0], grown[0])
        assertEquals(listOf("one\n\n", "two more\n\n", "three"), grown)
        assertEquals(listOf("other\n\n", "text"), chunks.split("other\n\ntext"))
        assertEquals(listOf("[^1]: note\n\nsee[^1]"), chunks.split("[^1]: note\n\nsee[^1]"))
    }
}
