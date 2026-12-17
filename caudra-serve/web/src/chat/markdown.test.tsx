import { describe, expect, test } from "bun:test"
import type { ToolCallContent } from "@agentclientprotocol/sdk"
import { renderToStaticMarkup } from "react-dom/server"
import { prerender } from "react-dom/static"

import { SHOWN_CHARS } from "@/chat/budget"
import { Markdown, markdownBlocks } from "#web/chat/markdown"
import { linkable } from "@/chat/markdown-blocks"
import { emptySession } from "@/chat/reducer"
import { thoughtHeader } from "@/chat/reasoning-summary"
import { createAppStore, StoreContext } from "@/store"
import { MessageList } from "#web/chat/message-list"
import { OPEN_IMAGE } from "#web/media/row"
import { sourceOf } from "@/test/transcript"
import { ToolContent } from "#web/chat/tool-content"
import type { Role } from "@/chat/types"

const RECORDING = new URL("./fixtures/second-tab.jsonl", import.meta.url)
const FENCE_LINE = /^\s*```/m
const MARKUP_SLACK = 4 * 1024
const SOURCE_SPANS = / data-source-(?:start|end|atomic)="[^"]*"/g
const TEXT_SEPARATOR = "<!-- -->"
const HUGE_BYTES = 8 * 1024 * 1024
const REPLY = [
  "Here is **bold** text.",
  "",
  "- first",
  "- second",
  "",
  "```ts",
  "const answer = 42",
  "```",
  "",
  "[click me](javascript:alert(1)) and [docs](https://caudra.ai/docs/)",
].join("\n")
const ALIGNED_TABLE = ["| Name | Kind | Size |", "| :-- | :-: | --: |", "| a | file | 42 |"].join("\n")
const DETAILS = ["<details><summary>More</summary>", "", "Inside **bold**.", "", "</details>"].join("\n")
const UNSAFE_HTML = '<script>alert(1)</script><iframe src="https://example.com/"></iframe><span style="color:red" onclick="steal()">styled</span>'
const HTML_LINKS = '<a href="javascript:alert(1)">script</a> <a href="#x">fragment</a> <a href="https://caudra.ai/">web</a>'
const PICTURE = '<picture><source media="(prefers-color-scheme: dark)" srcset="https://example.com/dark.png"><img src="https://example.com/light.png" alt="Hero"></picture>'
const BADGE = '<a href="https://caudra.ai/"><img src="https://img.shields.io/badge/docs-blue" alt="Docs"></a>'
const CENTERED = '<p align="center">Caudra</p>'
const COMMENTED = "Before.\n\n<!-- a template hint -->\n\nAfter."
const RAW_IMAGE = "look <img src=x onerror=alert(1)> here"
const REMOTE_IMAGE = "Remote image: "
const PARENT = "parent"
const FOOTNOTE = "The footnote itself."
const REFERENCED = [
  "Read [the docs][docs] first.[^1]",
  "",
  "Then build.",
  "",
  "[docs]: https://caudra.ai/docs/",
  "",
  `[^1]: ${FOOTNOTE}`,
].join("\n")

const BLOCKQUOTED = ["Read [the docs][docs].", "", "Then build.", "", "> [docs]: https://caudra.ai/docs/"].join("\n")
const ESCAPED_LABEL = ["Read [the docs][a\\]b].", "", "Then build.", "", "[a\\]b]: https://caudra.ai/docs/"].join("\n")
const FRAGMENT_LINKS = "[Verify](#code=abc) or [the note](#user-content-fn-1)"
const NOTED = (note: string) => `A claim.[^1]\n\n[^1]: ${note}`
const NOTES = ["The first reply's note.", "The second reply's note."]
const INLINE_MATH = '<math xmlns="http://www.w3.org/1998/Math/MathML"><semantics>'
const DISPLAY_MATH = '<math xmlns="http://www.w3.org/1998/Math/MathML" display="block">'

/** `text` rendered as a document with HTML, once its parser has loaded. */
async function asDocument(text: string): Promise<string> {
  const { prelude } = await prerender(<Markdown text={text} html />)
  return new Response(prelude).text()
}

/** Markup without the source spans every element drawn from Markdown carries. */
const withoutSources = (markup: string) => markup.replace(SOURCE_SPANS, "")

const said = (role: Role, text: string) =>
  withoutSources(renderToStaticMarkup(<MessageList transcript={sourceOf([{ type: "message", key: "m", role, text }])} />))

/** What the agent said, once the renderers it loads lazily have loaded. */
async function saidLoaded(text: string): Promise<string> {
  const { prelude } = await prerender(<MessageList transcript={sourceOf([{ type: "message", key: "m", role: "agent", text }])} />)
  return withoutSources(await new Response(prelude).text()).replaceAll(TEXT_SEPARATOR, "")
}

/** The rendered markup of each agent reply in `texts`, rendered together. */
function replies(texts: string[]): string[] {
  const items = texts.map((text, index) => ({ type: "message" as const, key: `m${index}`, role: "agent" as const, text }))
  return withoutSources(renderToStaticMarkup(<MessageList transcript={sourceOf(items)} />)).split('data-testid="agent-message"').slice(1)
}

/** The ids the footnote reference and the footnote of `markup` carry. */
function footnoteIds(markup: string): { reference: string | undefined; note: string | undefined } {
  return {
    reference: /<button type="button" id="([^"]+)-fnref-1"/.exec(markup)?.[1],
    note: /<li id="([^"]+)-fn-1"/.exec(markup)?.[1],
  }
}

/** `text` rendered as it streams in: up to the line before `mark`, then
 * through the line that holds it. */
function streamedUntil(text: string, mark: string): [string, string] {
  const at = text.indexOf(mark)
  return [said("agent", text.slice(0, text.lastIndexOf("\n", at))), said("agent", text)]
}

/** The text blocks of the shell card's updates in the recorded session. */
async function recordedShellOutput(): Promise<ToolCallContent[]> {
  const lines = (await Bun.file(RECORDING).text()).split("\n").filter(Boolean)
  return lines
    .map((line) => JSON.parse(line).frame?.params?.update)
    .filter((update) => update?.sessionUpdate === "tool_call_update")
    .flatMap((update) => (update.content ?? []) as ToolCallContent[])
    .filter((content) => content.type === "content" && content.content.type === "text")
}

describe("Markdown from the agent", () => {
  test("the recorded shell card renders its output with no fence lines", async () => {
    const outputs = await recordedShellOutput()
    expect(outputs.length).toBeGreaterThan(0)

    for (const content of outputs) {
      const markup = renderToStaticMarkup(<ToolContent content={content} />)
      expect(markup).toContain("<pre")
      expect(markup).not.toMatch(FENCE_LINE)
      expect(markup).not.toContain("```")
    }
  })

  test("a reply renders bold, a list and code, and no link for a javascript: target", () => {
    const markup = said("agent", REPLY)

    expect(markup).toContain("<strong>bold</strong>")
    expect(markup.match(/<li/g)?.length).toBe(2)
    expect(markup).toContain('data-testid="code-block"')
    expect(markup).toContain("const answer = 42")
    expect(markup).not.toContain("javascript:")
    expect(markup).toContain("<span>click me</span>")
    expect(markup).toContain('href="https://caudra.ai/docs/" target="_blank" rel="noopener noreferrer"')
  })

  test("a table keeps the alignment its columns ask for", () => {
    const markup = said("agent", ALIGNED_TABLE)

    expect(markup).toContain('<th style="text-align:left">Name</th>')
    expect(markup).toContain('<th style="text-align:center">Kind</th>')
    expect(markup).toContain('<td style="text-align:right">42</td>')
  })

  test("raw HTML in a reply renders as text", () => {
    const markup = said("agent", RAW_IMAGE)

    expect(markup).not.toContain("<img")
    expect(markup).toContain("&lt;img src=x onerror=alert(1)&gt;")
  })

  test("a remote image renders as a link to it, never fetched", () => {
    const markup = said("agent", "![the chart](https://example.com/chart.png) ![x](data:image/png;base64,AAAA)")

    expect(markup).not.toContain("<img")
    expect(markup).toContain('href="https://example.com/chart.png"')
    expect(markup).toContain(`${REMOTE_IMAGE}the chart</a>`)
    expect(markup).not.toContain("data:image")
  })

  test("a local image renders as a thumbnail that opens the viewer", () => {
    const markup = said("agent", "See ![the chart](/project/chart.png) here.")

    expect(markup).not.toContain("<img")
    expect(markup).toContain('aria-label="Open image: the chart"')
    expect(markup).toMatch(/<p[^>]*>See (?:<span[^>]*>)+<button/)
  })

  test("a subagent's relative image resolves in its parent's directory, the one the store knows", () => {
    const store = createAppStore({
      fetch: () => new Promise(() => undefined),
      storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
      openSocket: () => new Promise(() => undefined),
      route: { read: () => null, write: () => undefined },
      schedule: queueMicrotask,
      newPromptId: () => crypto.randomUUID(),
      setTimeout: () => () => undefined
    })
    store.setState({ sessions: { [PARENT]: emptySession(PARENT, "/project") } })
    const markup = renderToStaticMarkup(
      <StoreContext.Provider value={store}>
        <MessageList transcript={sourceOf([{ type: "message", key: "m", role: "agent", text: "![the chart](chart.png)" }])} sessionId={`${PARENT}/child`} rootSessionId={PARENT} />
      </StoreContext.Provider>
    )

    expect(markup).toContain(`aria-label="${OPEN_IMAGE}the chart"`)
  })

  test("a prompt renders markdown with the same safety rules as a reply", () => {
    expect(said("user", REPLY)).toContain("Here is <strong>bold</strong> text.")
    expect(said("user", REPLY)).not.toContain("javascript:")
  })

  test("a huge reply is cut to a page before it is parsed", () => {
    const markup = said("agent", "z".repeat(HUGE_BYTES))

    expect(markup.length - said("agent", "").length).toBeLessThan(SHOWN_CHARS + MARKUP_SLACK)
    expect(markup).toContain("1 more line")
  })

  test("a reference link and a footnote defined in other blocks render", () => {
    const markup = said("agent", REFERENCED)

    expect(markup).toContain('href="https://caudra.ai/docs/" target="_blank" rel="noopener noreferrer"')
    expect(footnoteIds(markup).reference).toBeDefined()
    expect(footnoteIds(markup).note).toBe(footnoteIds(markup).reference)
    expect(markup).toContain(FOOTNOTE)
    expect(markup).not.toContain("[^1]")
    expect(markup).not.toContain("][docs]")
  })

  test("a streamed reply links its reference once the definition arrives", () => {
    const defined = REFERENCED.indexOf("[docs]:")
    const before = said("agent", REFERENCED.slice(0, defined))
    const after = said("agent", REFERENCED.slice(0, REFERENCED.indexOf("\n", defined)))

    expect(before).not.toContain("https://caudra.ai/docs/")
    expect(after).toContain('href="https://caudra.ai/docs/"')
  })

  test.each([
    ["inside a blockquote", BLOCKQUOTED, "> [docs]:"],
    ["under a label with an escaped ]", ESCAPED_LABEL, "[a\\]b]:"],
  ])("a streamed reference defined %s links once the definition arrives", (_name, text, definition) => {
    const [before, after] = streamedUntil(text, definition)

    expect(before).not.toContain("https://caudra.ai/docs/")
    expect(after).toContain('href="https://caudra.ai/docs/" target="_blank" rel="noopener noreferrer"')
  })

  test("a fragment link the agent wrote renders as text", () => {
    const markup = said("agent", FRAGMENT_LINKS)

    expect(markup).not.toContain("<a ")
    expect(markup).not.toContain('href="#')
    expect(markup).not.toContain("#code=abc")
    expect(markup).toContain("<span>Verify</span>")
    expect(markup).toContain("<span>the note</span>")
  })

  test("footnotes jump within their own reply and never through the address", () => {
    const [first, second] = replies(NOTES.map(NOTED)).map(footnoteIds)

    expect(first!.reference).toBeDefined()
    expect(first!.note).toBe(first!.reference)
    expect(second!.note).toBe(second!.reference)
    expect(second!.reference).not.toBe(first!.reference)
    expect(replies(NOTES.map(NOTED)).join("")).not.toContain('href="#')
  })

  test.each([
    ["money stays text", "It costs $5 and $10.", "$5 and $10", "<math"],
    ["shell paths stay literal", "Final logs $TMPDIR/passage-{web,rust}.log. Run: CAUDRA_BIN=$TMPDIR/caudra-ui-ux TMPDIR=/tmp", "$TMPDIR/passage-{web,rust}.log. Run: CAUDRA_BIN=$TMPDIR/caudra-ui-ux", "<math"],
    ["math beside a shell path still renders", "Use $HOME/out for $x^2$.", INLINE_MATH, "\\$HOME"],
    ["a ratio is not a shell path", "Compute $AB/CD$.", INLINE_MATH, DISPLAY_MATH],
    ["a dollar equation is inline math", "Grows as $2^n$ here.", INLINE_MATH, DISPLAY_MATH],
    ["a lone $$ paragraph is display math", "$$x^2$$", DISPLAY_MATH, "<p class"],
    ["LaTeX inline delimiters are inline math", "Take \\(x\\) here.", INLINE_MATH, "\\("],
    ["LaTeX display delimiters are display math", "\\[\nx\n\\]", DISPLAY_MATH, "\\["],
  ])("%s", async (_name, text, shown, absent) => {
    const markup = await saidLoaded(text)

    expect(markup).toContain(shown)
    expect(markup).not.toContain(absent)
  })

  test("huge reasoning stays collapsed with a bounded title", () => {
    const huge = "r".repeat(HUGE_BYTES)
    const markup = said("thought", `**${huge}**\n\n${huge}`)

    expect(markup.length).toBeLessThan(SHOWN_CHARS + MARKUP_SLACK)
    expect(markup).toContain('aria-expanded="false"')
    expect(markup).toContain(thoughtHeader(huge, false))
  })
})

describe("HTML in a document", () => {
  test("a reply shows HTML as text", () => {
    expect(said("agent", DETAILS)).toContain("&lt;details&gt;")
    expect(said("agent", DETAILS)).not.toContain("<details")
  })

  test("details spanning blank lines render as one element with Markdown inside", async () => {
    const markup = await asDocument(DETAILS)

    expect(markup).toMatch(/<details><summary>More<\/summary>\s*<p>Inside <strong>bold<\/strong>\.<\/p>\s*<\/details>/)
  })

  test("scripts, frames, styles, handlers and comments are dropped", async () => {
    const markup = await asDocument(`${UNSAFE_HTML}\n\n${COMMENTED}`)

    expect(markup).toContain("<span>styled</span>")
    for (const absent of ["script", "alert", "iframe", "style=", "onclick", "steal", "template hint"]) {
      expect(markup).not.toContain(absent)
    }
  })

  test("HTML links follow the same rules as Markdown links", async () => {
    const markup = await asDocument(HTML_LINKS)

    expect(markup).toContain("<span>script</span>")
    expect(markup).toContain("<span>fragment</span>")
    expect(markup).not.toContain('href="#')
    expect(markup).not.toContain("javascript:")
    expect(markup).toContain('href="https://caudra.ai/" target="_blank" rel="noopener noreferrer"')
  })

  test("a picture shows as one link to its image, never fetched", async () => {
    const markup = await asDocument(PICTURE)

    expect(markup).not.toContain("<img")
    expect(markup).not.toContain("<source")
    expect(markup).not.toContain("dark.png")
    expect(markup).toContain('href="https://example.com/light.png"')
    expect(markup).toContain(`${REMOTE_IMAGE}<!-- -->Hero</a>`)
  })

  test.each([
    ["Markdown", "[![Docs](https://img.shields.io/badge/docs-blue)](https://caudra.ai/)"],
    ["HTML", BADGE],
  ])("a %s badge is one link to its target, labelled with its image", async (_name, text) => {
    const markup = await asDocument(text)

    expect(markup.match(/<a /g)?.length).toBe(1)
    expect(markup).toContain('href="https://caudra.ai/"')
    expect(markup).toContain(`${REMOTE_IMAGE}<!-- -->Docs</a>`)
  })

  test("alignment survives", async () => {
    expect(await asDocument(CENTERED)).toContain(CENTERED)
  })

  test("footnote ids carry the text's prefix once, and math still renders", async () => {
    const markup = await asDocument(`Grows as $2^n$.${NOTED(FOOTNOTE)}`)
    const { reference, note } = footnoteIds(markup)

    expect(reference).toBeDefined()
    expect(note).toBe(reference)
    expect(markup).not.toContain("user-content-")
    expect(markup).toContain('class="katex"')
  })
})

describe("streaming blocks", () => {
  test("the blocks put back together are the text", () => {
    expect(markdownBlocks(REPLY).join("")).toBe(REPLY)
    expect(markdownBlocks(REPLY).length).toBe(3)
  })

  test("a fence with blank lines, and a list with blank lines, stay one block", () => {
    const fenced = "```\na\n\nb\n```\n"
    const list = "- a\n\n- b\n\n  more of b\n"

    expect(markdownBlocks(fenced)).toEqual([fenced])
    expect(markdownBlocks(list)).toEqual([list])
  })

  test("display math with a blank line stays one block", () => {
    const math = "$$\na\n\n= b\n$$\n"

    expect(markdownBlocks(math)).toEqual([math])
  })

  test("as a reply grows, every block but its last stays the same", () => {
    const blocks = markdownBlocks(REPLY)
    for (let end = 0; end <= REPLY.length; end++) {
      const growing = markdownBlocks(REPLY.slice(0, end))
      expect(growing.slice(0, -1)).toEqual(blocks.slice(0, growing.length - 1))
    }
  })
})

describe("link targets", () => {
  test.each([
    ["https://caudra.ai/", "https://caudra.ai/"],
    ["mailto:hi@caudra.ai", "mailto:hi@caudra.ai"],
    ["javascript:alert(1)", null],
    [" JavaScript:alert(1)", null],
    ["data:text/html,hi", null],
    ["/relative", null],
  ])("%p links to %p", (href, target) => {
    expect(linkable(href)).toBe(target)
  })
})
