package ai.caudra.android.chat

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class MarkdownTest {
    @Test fun headingsListsAndQuotesKeepTheirContents() {
        val source = "## Steps\r\n1. first\r\n  - **next**\r\n> note\r\n---\r\n#not a heading\r\nlast line"
        assertEquals(
            listOf(
                Block.Heading("Steps", 2),
                Block.Item("1.", "first", 0),
                Block.Item("-", "**next**", 2),
                Block.Quote("note"),
                Block.Rule,
                Block.Prose("#not a heading\nlast line"),
            ),
            blocks(source),
        )
    }

    @Test fun streamedFencesKeepWhitespaceAndOnlyCloseWithAMatchingRun() {
        val body = "  val x = `name`  \n\n```\n~~~~\n```` not a closer"
        val partial = "````kotlin\n$body"
        val code = Block.Code("kotlin", body)
        assertEquals(listOf(code), blocks(partial))
        assertEquals(listOf(code, Block.Prose("after")), blocks("$partial\n`````  \nafter"))
        assertEquals(listOf(Block.Code("", "# literal\n")), blocks("~~~\n# literal\n"))
        assertEquals(listOf(Block.Code("", "")), blocks("```\n```"))
    }

    @Test fun inlineMarkupLeavesIdentifiersAndUnfinishedTextAlone() {
        assertEquals(
            listOf(
                Span("file_name_here ", Style.Plain), Span("bold", Style.Bold), Span(" ", Style.Plain),
                Span("note", Style.Italic), Span(" ", Style.Plain), Span("old", Style.Strike),
                Span(" ", Style.Plain), Span("**literal**", Style.Code), Span(" **partial", Style.Plain),
            ),
            spans("file_name_here __bold__ *note* ~~old~~ `**literal**` **partial"),
        )
        val text = "cost = 2 * 3 * 4; [pending](https://example.org"
        assertEquals(listOf(Span(text, Style.Plain)), spans(text))
    }

    @Test fun linksKeepTheExactDestinationForReviewAndCodeNeverLinks() {
        val url = "https://example.org:8443/path%20here"
        assertEquals(listOf(Span("label", Style.Link, url)), spans("[label]($url)"))
        assertEquals(listOf(Span(url, Style.Link, url)), spans("<$url>"))
        assertEquals(listOf(Span("[label]($url)", Style.Code)), spans("`[label]($url)`"))
        assertEquals(listOf(Span("Image: chart", Style.Link, url)), spans("![chart]($url)"))
        assertEquals(listOf(Span("Image: chart", Style.Image, "../chart.png")), spans("![chart](../chart.png)"))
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

    @Test fun unsafeOrUnsupportedLinksStayInertAndSelectable() {
        for (target in listOf(
            "javascript:alert(1)", "mailto:me@example.org", "file:///etc/hosts", "src/chat.kt:3", "//example.org",
            "https:example.org", "https://user:pass@example.org/", "https://example.org:99999/",
            "https://example.org/#code=private", "https://example.org/?ticket=private", "https://example.org/remote-media/ticket",
            "https://example.org/\u202efoo", "https://example.org/%0a", "https://example.org\\@other.example/",
        )) {
            val text = "See [link]($target)"
            assertEquals(listOf(Span(text, Style.Plain)), spans(text))
        }
    }

    @Test fun pageBoundariesPreserveCodePointsAndExpandingRestoresTheWholeSource() {
        val long = "a".repeat(SHOWN_CHARS - 1) + "\ud834\udd1eend"
        assertEquals(SHOWN_CHARS - 1, markdownPage(long, 1).length)
        assertEquals(long, markdownPage(long, 2))
        val lines = "x\r\n".repeat(SHOWN_LINES) + "last"
        assertEquals(SHOWN_LINES, markdownPage(lines, 1).lines().size)
        assertEquals(lines, markdownPage(lines, 2))
    }

    @Test fun excessiveMarkupFallsBackToLiteralTextWithoutDroppingTheTail() {
        val text = "`x`".repeat(10_000) + "[".repeat(20_000) + "end"
        val parts = spans(text)
        assertTrue(parts.size < 10_000)
        assertEquals(Span(text.substring((parts.size - 1) * 3), Style.Plain), parts.last())
    }
}
