import { afterEach, describe, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { SECTION_BREAK } from "@/chat/copy-markdown"
import { CodeBlock } from "#web/chat/code-block"
import { Markdown } from "#web/chat/markdown"
import { SHOW_REASONING, Thinking } from "#web/chat/thinking"
import { Text } from "#web/chat/tools/bodies/kit"
import { copyAsMarkdown, MESSAGE_LIST, selectionMarkdown, THOUGHT_TITLE } from "#web/chat/selection-markdown"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const MIXED = "# Title with **bold**\n\nA paragraph with `code` and *italic*.\n\n- first item\n- second item\n\n```rust\nfn main() {}\n```\n\n| Name | Value |\n| --- | --- |\n| foo | 42 |\n\nTrailing text."
const TABLE = "| **Name** | Type | Cost |\n| :--- | :---: | ---: |\n| [*Alpine*](#alpine) | | `a\\|b` |\n| 水𐐷山 | red &amp; blue | **last** |"
const PROMPT = "Run **it**"
const REPLY = "Done, see `out.txt`."
const COMMAND = "ls -la"
const THOUGHT = "Checking the plan"
const SCRIPT = "cd web\nbun run typecheck"
const OUTPUT = "first\nsecond\nthird"

let root: Root | null = null

async function mount(children: ReactNode): Promise<HTMLElement> {
  const container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  await act(async () => root!.render(<div {...{ [MESSAGE_LIST]: true }}>{children}</div>))
  return container.firstElementChild as HTMLElement
}

function Row({ kind, index, children }: { kind: string; index: number; children: ReactNode }) {
  return <div data-row-key={`row-${index}`} data-row-index={index} data-kind={kind}>{children}</div>
}

function Reply({ text, index = 0, kind = "reply", streaming = false }: { text: string; index?: number; kind?: string; streaming?: boolean }) {
  return <Row kind={kind} index={index}><article><button type="button">⋮</button><Markdown text={text} streaming={streaming} /></article></Row>
}

/** The point `at` characters into the first text node in `root` holding `text`, from its start. */
function pointIn(root: Element, text: string, at = 0): [Text, number] {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT)
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const index = (node as Text).data.indexOf(text)
    if (index >= 0) return [node as Text, index + at]
  }
  throw new Error(`no text ${text}`)
}

function between(start: [Text, number], end: [Text, number]): Range {
  const range = document.createRange()
  range.setStart(...start)
  range.setEnd(...end)
  return range
}

function whole(root: Element): Range {
  const range = document.createRange()
  range.selectNodeContents(root)
  return range
}

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.getSelection()?.removeAllRanges()
  document.body.replaceChildren()
})

describe("copying one reply", () => {
  test.each<[string, string]>([
    ["mixed_document", MIXED],
    ["heading_hashes", "# Heading"],
    ["emphasis_delimiters", "**bold** and _italic_"],
    ["bullets", "- alpha\n- beta"],
    ["code_fences", "```rust\nfn x() {}\n```"],
    ["table_pipes", "| a | b |\n| --- | --- |\n| 1 | 2 |"],
    ["inline_code_backticks", "Use `cargo test` now."],
    ["display_math", "$$\nE = mc^2\n$$"],
    ["currency_is_not_math", "It costs $5 and $10 total."],
    ["two_code_blocks_and_prose", "Before.\n\n```sh\nls\n```\n\nBetween.\n\n````text\n```\n````\n\nAfter."],
  ])("selecting all of %s copies its source", async (_name, text) => {
    const list = await mount(<Reply text={text} />)
    expect(selectionMarkdown(whole(list), list)).toBe(text)
  })

  test("a sweep that stops inside a word keeps the emphasis before it", async () => {
    const list = await mount(<Reply text="Some **bold** words" />)
    expect(selectionMarkdown(between(pointIn(list, "Some"), pointIn(list, "words", 2)), list)).toBe("Some **bold** wo")
  })

  test("a sweep that starts inside emphasis keeps its opening", async () => {
    const list = await mount(<Reply text="Some **bold** words" />)
    expect(selectionMarkdown(between(pointIn(list, "bold"), pointIn(list, "words", 5)), list)).toBe("**bold** words")
  })

  test("a sweep from a list item's text keeps its marker", async () => {
    const list = await mount(<Reply text={"- alpha\n- beta"} />)
    expect(selectionMarkdown(between(pointIn(list, "beta"), pointIn(list, "beta", 4)), list)).toBe("- beta")
  })

  test("a sweep that ends inside a code block copies all of it", async () => {
    const expected = "Intro.\n\n```sh\nls\n```"
    const list = await mount(<Reply text={`${expected}\n\nAfter.`} />)
    expect(selectionMarkdown(between(pointIn(list, "Intro"), pointIn(list, "ls", 1)), list)).toBe(expected)
  })

  test("a streaming reply, its words each in a span, copies the same source", async () => {
    const list = await mount(<Reply text={MIXED} streaming />)
    expect(list.querySelector("[data-stream-word]")).not.toBeNull()
    expect(selectionMarkdown(whole(list), list)).toBe(MIXED)
  })

  test("a selection across a long streaming paragraph preserves inline Markdown", async () => {
    const middle = "Check **this** in `src/main.rs` now. ".repeat(150)
    const list = await mount(<Reply text={`Earlier.\n\nBefore Start ${middle}End later.`} streaming />)
    expect(selectionMarkdown(between(pointIn(list, "Start"), pointIn(list, "End", 3)), list)).toBe(`Start ${middle}End`)
  })

  test("a sweep through a streaming reply that stops inside a word keeps the emphasis before it", async () => {
    const list = await mount(<Reply text="Some **bold** words" streaming />)
    expect(selectionMarkdown(between(pointIn(list, "Some"), pointIn(list, "words", 2)), list)).toBe("Some **bold** wo")
  })

  test("a sweep inside one code block is left to the browser", async () => {
    const list = await mount(<Reply text={"```sh\nls -la\n```"} />)
    expect(selectionMarkdown(between(pointIn(list, "ls"), pointIn(list, "ls", 2)), list)).toBeNull()
  })
})

describe("copying a table", () => {
  test.each([false, true])("copies selected cell text with streaming=%s", async (streaming) => {
    const list = await mount(<Reply text={TABLE} streaming={streaming} />)
    if (streaming) expect(list.querySelector("td [data-stream-word]")).not.toBeNull()
    expect(selectionMarkdown(between(pointIn(list, "Alpine", 1), pointIn(list, "Alpine", 5)), list)).toBe("lpin")
    expect(selectionMarkdown(between(pointIn(list, "Name", 4), pointIn(list, "Cost")), list)).toBe("Type")
    expect(selectionMarkdown(between(pointIn(list, "Cost", 4), pointIn(list, "Alpine", 2)), list)).toBe("Al")
    expect(selectionMarkdown(between(pointIn(list, "水𐐷山", 1), pointIn(list, "水𐐷山", 3)), list)).toBe("𐐷")
    expect(selectionMarkdown(between(pointIn(list, "Type", 2), pointIn(list, "blue", 2)), list)).toBe("pe\tCost\nAlpine\t\ta|b\n水𐐷山\tred & bl")
    expect(selectionMarkdown(between(pointIn(list, "Name"), pointIn(list, "last", 4)), list)).toBe(TABLE)
  })

  test("a row selection keeps its empty cells", async () => {
    const list = await mount(<Reply text={"| A | B | C |\n| - | - | - |\n| | center | |"} />)
    expect(selectionMarkdown(whole(list.querySelector("tbody tr")!), list)).toBe("\tcenter\t")
  })

  test("an empty table still distinguishes a row from the whole table", async () => {
    const text = "| | |\n| - | - |\n| | |"
    const list = await mount(<Reply text={text} />)
    expect(selectionMarkdown(whole(list.querySelector("tbody tr")!), list)).toBe("\t")
    expect(selectionMarkdown(whole(list.querySelector("table")!), list)).toBe(text)
  })

  test("a partial copy keeps the selected HTML but omits markup from plain text", async () => {
    const list = await mount(<Reply text={TABLE} />)
    document.getSelection()!.addRange(between(pointIn(list, "Name", 1), pointIn(list, "Type", 2)))
    const data = new DataTransfer()
    copyAsMarkdown(new ClipboardEvent("copy", { cancelable: true, clipboardData: data }), list)
    expect(data.getData("text/plain")).toBe("ame\tTy")
    expect(data.getData("text/html")).toMatch(/<strong[^>]*>ame<\/strong>/)
  })

  test("only the covered table text replaces its source beside prose", async () => {
    const list = await mount(<Reply text={`Intro **here**.\n\n${TABLE}\n\nAfter *that*.`} />)
    const intro = pointIn(list, "Intro")
    const after = pointIn(list, "After", 5)
    expect(selectionMarkdown(between(intro, pointIn(list, "Alpine", 2)), list)).toBe("Intro **here**.\n\nName\tType\tCost\nAl")
    expect(selectionMarkdown(between(pointIn(list, "blue", 1), after), list)).toBe("lue\tlast\n\nAfter")
    expect(selectionMarkdown(between(intro, pointIn(list, "last", 4)), list)).toBe(`Intro **here**.\n\n${TABLE}`)
    expect(selectionMarkdown(between(pointIn(list, "Name"), after), list)).toBe(`${TABLE}\n\nAfter`)
  })

  test("a sweep across tables keeps the complete table and prose between them", async () => {
    const list = await mount(<Reply text={`| Left |\n| --- |\n| Alpha |\n\nNext **up**.\n\n${TABLE}\n\n| Right |\n| --- |\n| Beta |`} />)
    expect(selectionMarkdown(between(pointIn(list, "Alpha", 2), pointIn(list, "Right", 3)), list)).toBe(`pha\n\nNext **up**.\n\n${TABLE}\n\nRig`)
  })
})

describe("copying several rows", () => {
  test("copying an open thought leaves out the preview control", async () => {
    const list = await mount(
      <>
        <Row kind="thinking" index={0}>
          <Thinking item={{ type: "message", role: "thought", key: "thought", text: THOUGHT.repeat(300) }} />
        </Row>
        <Reply index={1} text={REPLY} />
      </>
    )
    expect(list.textContent).toContain(SHOW_REASONING)
    const copied = selectionMarkdown(whole(list), list)
    expect(copied).toContain(THOUGHT)
    expect(copied).not.toContain(SHOW_REASONING)
  })

  test("each row is a section under its heading, collapsed rows only their line", async () => {
    const list = await mount(
      <>
        <Reply kind="prompt" index={0} text={PROMPT} />
        <Row kind="thinking" index={1}>
          <section className="thought" {...{ [THOUGHT_TITLE]: THOUGHT }}>
            <div className="thought-header"><button type="button" className="thought-line" aria-expanded={false}><span className="thought-title">Thought: {THOUGHT}</span><span className="thought-time">· 3s</span></button></div>
          </section>
        </Row>
        <Row kind="tool" index={2}>
          <section className="tool" data-tool="shell" data-status="succeeded" data-open="true">
            <div className="tool-header"><button type="button" className="tool-toggle" aria-expanded><span className="tool-verb">Ran</span><span className="tool-target">{COMMAND}</span></button><button type="button">⋮</button></div>
            <div className="tool-body"><pre>total 0</pre></div>
          </section>
        </Row>
        <Reply index={3} text={REPLY} />
      </>
    )
    expect(selectionMarkdown(whole(list), list)).toBe(
      [
        `## User\n\n${PROMPT}`,
        `## Thinking: ${THOUGHT}\n\n_View: collapsed | Duration: 3s_`,
        `## Tool: \`shell\`\n\n_Status: success | View: open_\n\nRan ${COMMAND}\n\n\`\`\`\`text\n\`\`\`text\ntotal 0\n\`\`\`\n\`\`\`\``,
        `## Assistant\n\n${REPLY}`,
      ].join(SECTION_BREAK)
    )
  })

  test("a copy fills the clipboard with the Markdown and keeps the HTML", async () => {
    const list = await mount(<><Reply kind="prompt" index={0} text={PROMPT} /><Reply index={1} text={REPLY} /></>)
    document.getSelection()!.removeAllRanges()
    document.getSelection()!.addRange(whole(list))
    const data = new DataTransfer()
    const event = new ClipboardEvent("copy", { bubbles: true, cancelable: true, clipboardData: data })
    copyAsMarkdown(event, list)
    expect(event.defaultPrevented).toBe(true)
    expect(data.getData("text/plain")).toBe(`## User\n\n${PROMPT}${SECTION_BREAK}## Assistant\n\n${REPLY}`)
    expect(data.getData("text/html")).toMatch(/<strong[^>]*>it<\/strong>/)
  })
})

describe("copying numbered lines", () => {
  test("a command and its output copy without their line numbers", async () => {
    const list = await mount(
      <Row kind="tool" index={0}>
        <section className="tool" data-tool="shell" data-status="succeeded" data-open="true">
          <div className="tool-body"><CodeBlock text={SCRIPT} language="shellscript" numbered /><Text text={`${OUTPUT}\n`} numbered /></div>
        </section>
      </Row>
    )
    expect(selectionMarkdown(whole(list), list)).toBe(`\`\`\`shellscript\n${SCRIPT}\n\`\`\`\n\n\`\`\`text\n${OUTPUT}\n\`\`\``)
  })
})
