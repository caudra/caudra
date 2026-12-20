import { afterEach, describe, expect, test } from "bun:test"
import { act, Profiler } from "react"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { Markdown } from "#web/chat/markdown"
import { markdownBlocks, streamingText, wholeDocument } from "@/chat/markdown-blocks"
import { mathDelimiters } from "@/chat/math-syntax"
import { thoughtHeader } from "@/chat/reasoning-summary"
import { ConversationRunning } from "@/chat/streaming"
import { STREAM_WORD } from "@/chat/stream-reveal"
import { LIVE_REASONING, Thinking } from "#web/chat/thinking"
import { FOLLOWING } from "#web/chat/tools/window"
import { PAUSED, RESUME } from "@/chat/output-box"
import { TranscriptContext, fixedTranscript } from "@/chat/transcript"
import { sessionOf } from "@/test/transcript"
import type { MessageItem } from "@/chat/types"
import { useHighlightNear } from "#web/chat/highlight-near"
import { createMediaResolver, MediaResolver } from "#web/media/remote"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const CASES = [
  "````ts\n```\n\nconst x = 1\n````\n\nDone.",
  "~~~ts\nline\n\nline\n~~~~\n\nDone.",
  "- first\n\n  continuation\n\n- second\n\nDone.",
  "1. first\n\n2. second\n\nDone.",
  "| A | B |\n| --- | --- |\n| x | y |\n\nDone.",
  "> first\n>\n> second\n\n> third\n\nDone.",
  "$$\nx\n\n= y\n$$\n\nDone.",
  "first\r\n\r\nsecond\r\n\r\nDone.",
]
const STREAM_WORD_SELECTOR = `[${STREAM_WORD}]`
// Eight paragraphs fill the 4 KiB window without rendering hundreds of individual deltas.
const thoughtParagraph = (index: number) => `Step ${index}`.padEnd(510, ".") + "\n\n"
let root: Root | undefined
afterEach(() => {
  if (root) act(() => root!.unmount())
  root = undefined
  document.body.replaceChildren()
})

describe("safe streaming boundaries", () => {
  test.each(CASES)("frozen prefixes survive every delta: %s", (text) => {
    const final = markdownBlocks(text)
    expect(final.join("")).toBe(text)
    expect(final.length).toBeGreaterThan(1)
    for (let end = 0; end <= text.length; end++) {
      const blocks = markdownBlocks(text.slice(0, end))
      expect(blocks.slice(0, -1)).toEqual(final.slice(0, blocks.length - 1))
    }
  })

  test.each(["[docs]: https://example.com", "> [docs]: /file", "[^note]: body", "See [docs][ref]."])("document-wide syntax opts out: %s", (text) => {
    expect(wholeDocument(text)).toBe(true)
  })

  test.each([
    ["Read **bold", "Read **bold**"],
    ["Read **bold**", "Read **bold**"],
    ["Read _it", "Read _it_"],
    ["Read `code", "Read `code`"],
    ["Done.\nRead **bold", "Done.\nRead **bold**"],
    ["Read [link](https://exa", "Read link"],
    ["Read [link](https://example.com)", "Read [link](https://example.com)"],
    ["Read [link](https://example.com/a(b)", "Read link"],
    ["Read [link](https://example.com/a(b))", "Read [link](https://example.com/a(b))"],
    ["Read *", "Read"],
    ["Read $x^", "Read $x^"],
    ["Read $x^2$ now", "Read $x^2$ now"],
    ["Read \\(x", "Read \\(x"],
    ["$$\nx^2\n", ""],
    ["$$\nx^2\n$$not a closing fence", ""],
    ["\\[\nx^2\n", ""],
    ["Before **it\n\n$$\nx^2\n", "Before **it**\n\n"],
    ["```ts\nconst open = `", "```ts\nconst open = `"],
  ])("closes incomplete constructs and holds open display math: %s", (text, expected) => {
    expect(streamingText(mathDelimiters(text))).toBe(expected)
  })

  test.each([
    "Notes go in `notes.md` (~3000 words).\n\nNext.",
    "Costs $5 per run.\n\nNext.",
    "Edit notes/*.md files.\n\nNext.",
    "See item [1]\n\nNext.",
    "Wrapped `code\nspan` here.\n\nNext.",
  ])("a stray delimiter on a finished line never hides what follows: %s", (text) => {
    expect(streamingText(mathDelimiters(text))).toBe(text)
  })

  test("a half-written image shows its label and nothing is fetched or resolved", () => {
    const resolver = createMediaResolver({ kind: "integration" }, { base: "https://forge.example.test/page", fetch: () => Promise.reject(new Error()) })
    const html = renderToStaticMarkup(<MediaResolver value={resolver}><Markdown streaming text="Read ![shot](./sh" /></MediaResolver>)
    expect(html).toContain("<span>shot</span>")
    expect(html).not.toContain("forge.example.test")
    expect(html).not.toContain("<img")
  })

  test("a partial fence is code immediately and a partial table becomes a table", () => {
    expect(renderToStaticMarkup(<Markdown streaming text={"```typescript\nconst x ="} />)).toContain('data-testid="code-block"')
    expect(renderToStaticMarkup(<Markdown streaming text={"| A | B |\n| --- | --- |\n| x"} />)).toContain("<table>")
  })

  test.each(["End.", "A **word** in `text` ", "[a link](https://example.com)", "A `two word` span", "A **bold phrase**", "www.example.com", "\n# Heading"])("long live prose preserves the full parse and source offsets: %s", tail => {
    const text = `Intro.\n\n${"A **word** in `text` ".repeat(220)}${tail}`
    const paragraph = (streaming: boolean) => {
      const host = document.createElement("div")
      host.innerHTML = renderToStaticMarkup(<Markdown streaming={streaming} text={streaming ? text : streamingText(text)} />)
      return host.querySelectorAll("p")[1]!.outerHTML
    }
    expect(paragraph(true)).toBe(paragraph(false))
  })

  test("frozen block DOM and React renders stay untouched across tail deltas", () => {
    const host = document.createElement("div")
    document.body.append(host)
    root = createRoot(host)
    let commits = 0
    const draw = (tail: string) => act(() => root!.render(<Profiler id="markdown" onRender={() => commits++}><Markdown streaming text={`First **block**.\n\n${tail}`} /></Profiler>))
    draw("Second")
    const first = host.querySelector("p")!
    const strong = first.querySelector("strong")!
    const mutations: MutationRecord[] = []
    const observer = new MutationObserver((records) => mutations.push(...records))
    observer.observe(first, { childList: true, subtree: true, attributes: true, characterData: true })
    const before = commits
    for (let count = 1; count <= 20; count++) draw(`Second ${"word ".repeat(count)}`)
    mutations.push(...observer.takeRecords())
    observer.disconnect()
    expect(host.querySelector("p")).toBe(first)
    expect(first.querySelector("strong")).toBe(strong)
    expect(mutations).toHaveLength(0)
    expect(commits - before).toBe(20)
  })

  test("words reveal one by one: an appended word mounts alone and a growing word keeps its node", () => {
    const host = document.createElement("div")
    document.body.append(host)
    root = createRoot(host)
    const draw = (text: string) => act(() => root!.render(<Markdown streaming text={text} />))
    draw("Ship the fi")
    const [ship, the, growing] = host.querySelectorAll(STREAM_WORD_SELECTOR)
    draw("Ship the fix now")
    const words = [...host.querySelectorAll(STREAM_WORD_SELECTOR)]
    expect(words.map((word) => word.textContent)).toEqual(["Ship", "the", "fix", "now"])
    expect(words.slice(0, 3)).toEqual([ship, the, growing])
    act(() => root!.render(<Markdown text="Ship the fix now" />))
    expect(host.querySelector(STREAM_WORD_SELECTOR)).toBeNull()
    expect(host.textContent).toBe("Ship the fix now")
  })

  test("catching up a long reply reveals only recent words without trimming the reply", () => {
    const host = document.createElement("div")
    const long = "Long paragraph. ".repeat(500)
    host.innerHTML = renderToStaticMarkup(<Markdown streaming text={`Earlier.\n\n${long}\n\nLatest words.`} />)
    expect(host.querySelectorAll("p")[1]!.textContent).toBe(long.trim())
    expect([...host.querySelectorAll(STREAM_WORD_SELECTOR)].map((word) => word.textContent)).toEqual(["Latest", "words."])
  })

  test("a streaming link and inline code keep their text whole", () => {
    const html = renderToStaticMarkup(<Markdown streaming text="Open https://example.com/a and run `cargo test` now" />)
    expect(html).toContain(">https://example.com/a</a>")
    expect(html).toContain(">cargo test</code>")
    expect(html).toContain('<span data-stream-word="true">now</span>')
  })

  test("reveal is live-only and both reduced-effects gates disable it", async () => {
    expect(renderToStaticMarkup(<Markdown text="Saved." />)).not.toContain("data-streaming")
    expect(renderToStaticMarkup(<Markdown streaming text="Live." />)).toContain("data-streaming")
    const css = await Bun.file(new URL("./streaming.css", import.meta.url)).text()
    expect(css).toContain("prefers-reduced-motion: reduce")
    expect(css).toContain("[data-reduced-effects] .markdown[data-streaming]")
    expect(css).toContain(`[data-reduced-effects] .markdown[data-streaming] ${STREAM_WORD_SELECTOR}`)
    expect(css).not.toMatch(/transform:|height:|width:/)
  })
})

describe("thinking summary", () => {
  test("settled reasoning opens with the server's duration", () => {
    const host = document.createElement("div")
    host.innerHTML = renderToStaticMarkup(<Thinking item={{ type: "message", key: "thought", role: "thought", text: "**Cancellation boundaries**\n\nThe reasoning", durationMs: 3200 }} />)
    const line = host.querySelector(".thought-line")!
    expect(line.textContent).toBe(`${thoughtHeader("Cancellation boundaries", false)}· 3.2s`)
    expect(line.getAttribute("aria-expanded")).toBe("true")
    expect(host.querySelector(".thought-body")?.textContent).toBe("The reasoning")
  })

  test("the live window captures wheel only after focus, pauses its tail, and resumes", () => {
    const host = document.createElement("div")
    document.body.append(host)
    root = createRoot(host)
    let pageWheels = 0
    const draw = (text: string) => {
      const item: MessageItem = { type: "message", key: "thought", role: "thought", text }
      const session = sessionOf([item])
      act(() => root!.render(<div onWheel={() => pageWheels++}><TranscriptContext value={fixedTranscript(session)}><ConversationRunning value><Thinking item={item} /></ConversationRunning></TranscriptContext></div>))
    }
    draw("# Inspecting cancellation\nEarlier reasoning.\nNewest reasoning.")
    const window = host.querySelector<HTMLElement>(`[role="group"][aria-label="${LIVE_REASONING}"]`)!
    act(() => window.dispatchEvent(new WheelEvent("wheel", { deltaY: -1, bubbles: true })))
    expect(pageWheels).toBe(1)
    act(() => window.focus())
    act(() => window.dispatchEvent(new WheelEvent("wheel", { deltaY: -1, bubbles: true })))
    expect(pageWheels).toBe(1)
    const paused = window.textContent
    draw("# Inspecting cancellation\nEarlier reasoning.\nNewest reasoning.\nAppended while paused.")
    expect(window.textContent).toBe(paused)
    expect(host.textContent).toContain(`${PAUSED} · ${RESUME}`)
    const resume = [...host.querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent === RESUME)!
    act(() => resume.click())
    expect(window.textContent).toContain("Appended while paused.")
    expect(host.textContent).not.toContain(FOLLOWING)
    expect(host.querySelector(`[role="group"][aria-label="${LIVE_REASONING}"]`)).toBe(window)
    expect(host.querySelector('[data-testid="clock"]')).not.toBeNull()
  })

  test("a live window past its budget draws its earlier blocks again only when its start steps on", () => {
    const host = document.createElement("div")
    document.body.append(host)
    root = createRoot(host)
    const draw = (text: string) => {
      const item: MessageItem = { type: "message", key: "thought", role: "thought", text }
      act(() => root!.render(<TranscriptContext value={fixedTranscript(sessionOf([item]))}><ConversationRunning value><Thinking item={item} /></ConversationRunning></TranscriptContext>))
    }
    let text = Array.from({ length: 8 }, (_, index) => thoughtParagraph(index)).join("")
    draw(text)
    const first = () => host.querySelector(`[role="group"][aria-label="${LIVE_REASONING}"] .markdown > :first-child`)!
    expect(first().textContent).toContain("Step 0")
    text += thoughtParagraph(8)
    draw(text)
    const kept = first()
    expect(kept.textContent).toContain("Step 2")
    draw(text + thoughtParagraph(9))
    expect(first()).toBe(kept)
    expect(first().textContent).toContain("Step 2")
  })
})

test("code shares one observer and pauses again when it leaves the viewport", () => {
  const NativeObserver = globalThis.IntersectionObserver
  const observers: IntersectionObserverCallback[] = []
  globalThis.IntersectionObserver = class extends NativeObserver {
    constructor(callback: IntersectionObserverCallback, options?: IntersectionObserverInit) {
      super(callback, options)
      observers.push(callback)
    }
  }
  function Probe() {
    const { ref, near } = useHighlightNear()
    return <div ref={ref} data-near={near} />
  }
  try {
    const host = document.createElement("div")
    document.body.append(host)
    root = createRoot(host)
    act(() => root!.render(<><Probe /><Probe /></>))
    expect(observers).toHaveLength(1)
    const nodes = [...host.children]
    for (const near of [true, false, true]) {
      act(() => observers[0]!(nodes.map((target) => ({ target, isIntersecting: near }) as IntersectionObserverEntry), {} as IntersectionObserver))
      expect(nodes.map((node) => node.getAttribute("data-near"))).toEqual([String(near), String(near)])
    }
  } finally {
    globalThis.IntersectionObserver = NativeObserver
  }
})
