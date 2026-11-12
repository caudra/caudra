import { afterEach, describe, expect, test } from "bun:test"
import { act, Profiler } from "react"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { Markdown } from "@/chat/markdown"
import { markdownBlocks, streamingText, wholeDocument } from "@/chat/markdown-blocks"
import { mathDelimiters } from "@/chat/math-syntax"
import { LIVE_REASONING, thinkingTitle, Thinking } from "@/chat/thinking"
import { FOLLOWING, PAUSED, RESUME } from "@/chat/tools/window"
import { TranscriptContext, fixedTranscript } from "@/chat/transcript"
import { sessionOf } from "@/test/transcript"
import type { MessageItem } from "@/chat/types"
import { useHighlightNear } from "@/chat/highlight-near"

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
    ["Read **bold", "Read "],
    ["Read **bold**", "Read **bold**"],
    ["Read [link](https://exa", "Read "],
    ["Read [link](https://example.com)", "Read [link](https://example.com)"],
    ["Read [link](https://example.com/a(b)", "Read "],
    ["Read [link](https://example.com/a(b))", "Read [link](https://example.com/a(b))"],
    ["Read **bold\\**", "Read "],
    ["Read `code``", "Read "],
    ["Read $x^", "Read "],
    ["Read $x^2$", "Read $x^2$"],
    ["Read \\(x", "Read "],
    ["$$\nx^2\n", ""],
    ["$$\nx^2\n$$not a closing fence", ""],
    ["\\[\nx^2\n", ""],
    ["```ts\nconst open = `", "```ts\nconst open = `"],
    ["Read `code", "Read "],
  ])("holds incomplete constructs: %s", (text, expected) => {
    expect(streamingText(mathDelimiters(text))).toBe(expected)
  })

  test("a partial fence is code immediately and a partial table becomes a table", () => {
    expect(renderToStaticMarkup(<Markdown streaming text={"```typescript\nconst x ="} />)).toContain('data-testid="code-block"')
    expect(renderToStaticMarkup(<Markdown streaming text={"| A | B |\n| --- | --- |\n| x"} />)).toContain("<table>")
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

  test("reveal is live-only and both reduced-effects gates disable it", async () => {
    expect(renderToStaticMarkup(<Markdown text="Saved." />)).not.toContain("data-streaming")
    expect(renderToStaticMarkup(<Markdown streaming text="Live." />)).toContain("data-streaming")
    const css = await Bun.file(new URL("./streaming.css", import.meta.url)).text()
    expect(css).toContain("prefers-reduced-motion: reduce")
    expect(css).toContain("[data-reduced-effects] .markdown[data-streaming]")
    expect(css).not.toMatch(/transform:|height:|width:/)
  })
})

describe("thinking summary", () => {
  test.each([
    ["Partial sentence", true, ""],
    ["First sentence. More", true, "First sentence."],
    ["# First heading\nReason\n## New hea", true, "First heading"],
    ["# First heading\nReason\n## New heading\n", true, "New heading"],
    ["**Checking the race**\nMore", true, "Checking the race"],
    ["**Checking the race**", true, ""],
    ["**Checking the race**", false, "Checking the race"],
    ["# Heading with `code`\n", true, "Heading with code"],
  ])("%s (live %s)", (text, live, title) => expect(thinkingTitle(text, live)).toBe(title))

  test("settled reasoning is collapsed with the server's duration", () => {
    const markup = renderToStaticMarkup(<Thinking item={{ type: "message", key: "thought", role: "thought", text: "# Cancellation boundaries\nDetails", durationMs: 3200 }} />)
    expect(markup).toContain("Thought about Cancellation boundaries")
    expect(markup).toContain("3.2s")
    expect(markup).toContain('aria-expanded="false"')
    expect(markup).not.toContain("Details")
  })

  test("the live window captures wheel only after focus, pauses its tail, and resumes", () => {
    const host = document.createElement("div")
    document.body.append(host)
    root = createRoot(host)
    let pageWheels = 0
    const draw = (text: string) => {
      const item: MessageItem = { type: "message", key: "thought", role: "thought", text }
      const session = sessionOf([item])
      const owner = session.turns.owner[item.key]!
      session.turns = { ...session.turns, byId: { ...session.turns.byId, [owner]: { ...session.turns.byId[owner]!, state: "running" } } }
      act(() => root!.render(<div onWheel={() => pageWheels++}><TranscriptContext value={fixedTranscript(session)}><Thinking item={item} /></TranscriptContext></div>))
    }
    draw("# Inspecting cancellation\nEarlier reasoning.\nNewest reasoning.")
    act(() => host.querySelector<HTMLButtonElement>("button")!.click())
    const window = host.querySelector<HTMLPreElement>("pre")!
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
    expect(host.textContent).toContain(FOLLOWING)
    expect(host.querySelector(`[role="group"][aria-label="${LIVE_REASONING}"]`)).toBe(window)
    expect(host.querySelector('[data-testid="clock"]')).not.toBeNull()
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
