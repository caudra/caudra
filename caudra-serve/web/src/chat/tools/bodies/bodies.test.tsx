import { afterEach, describe, expect, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { ChangeView } from "@/acp/changes"
import { toolOutputSchema, type BatchEntry, type StructuredTool, type ToolOutput } from "@/acp/structured"
import { NO_ANSWER } from "@/chat/ask-words"
import { SUMMARY_CHARS } from "@/chat/budget"
import { OPEN_FULL } from "#web/chat/file-link"
import { LINK_STYLE } from "#web/chat/markdown"
import { emptySession, reduce } from "@/chat/reducer"
import { PRINTED, RETURNED } from "#web/chat/tools/bodies/code"
import { NOT_APPLIED, NOTHING_WRITTEN } from "#web/chat/tools/bodies/edit"
import { JsonTree, showWhole } from "#web/chat/tools/bodies/json-tree"
import { ExitInHeader, LiveOutput, MAX_NESTING, PAGE_ENTRIES } from "#web/chat/tools/bodies/kit"
import { FallbackBody, OutputBody, TOO_DEEP } from "#web/chat/tools/bodies/output"
import { bodyOf } from "#web/chat/tools/bodies/registry"
import { MAX_MARKED_LINE, MAX_MARKED_LINES, MAX_MARKS_PER_LINE } from "#web/chat/tools/bodies/search"
import { cutLine, filteredLine, OUTPUT_LIMIT, OUTPUT_REDUCTION, REDUCTION_LABELS, SHOW_FILTERED, SHOW_RAW, STDERR } from "#web/chat/tools/bodies/shell"
import { NOT_PICKED, PICKED } from "#web/chat/tools/bodies/text"
import { toolEntry } from "@/chat/tools/registry"
import { ToolRow } from "#web/chat/tools/row"
import { ServicesContext, TranscriptContext } from "@/chat/transcript"
import { EDIT } from "#web/diff/fixtures"
import type { ChatEvent } from "@/chat/types"
import { liveTranscript } from "@/test/transcript"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const fixtures = new URL("../../fixtures/structured/", import.meta.url)
const BODY_FIXTURE = /^body-.+\.json$/
const READ_ENTRY: BatchEntry = { tool: "file_read", effect: "mutating", summary: "a.rs", status: "Success", output: { Plain: { text: "deepest" } } }
const EXIT = "Exit 101"
const PRINTED_BYTES = 3 * 1024 * 1024
/** Long enough that a backtracking match of a nested quantifier never ends. */
const BACKTRACKING_RUN = 64
/** Well under the second the engine backtracks for before it gives up on a match. */
const PROMPT_MS = 500
const ANSWER_NOTE = "Ship it on Friday."
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function mount(node: ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(node))
  return container
}

function fixture(family: string): StructuredTool & { output: ToolOutput } {
  return JSON.parse(readFileSync(new URL(`body-${family}.json`, fixtures), "utf8"))
}

function body(family: string, input?: unknown): HTMLElement {
  return mount(<OutputBody output={fixture(family).output} scope={family} input={input} />)
}

function grep(groups: { line_nr: number; text: string; is_match: boolean }[][]): ToolOutput {
  return { GrepResult: { entries: [{ path: "a.txt", groups: groups.map((lines) => ({ lines })) }] } }
}

function button(container: HTMLElement, text: string): HTMLButtonElement {
  return [...container.querySelectorAll("button")].find((element) => element.textContent === text)!
}

/** A batch whose one entry is a batch, `levels` deep, each opened as a call that changed something is. */
function nested(levels: number): ToolOutput {
  let output: ToolOutput = { Batch: { entries: [READ_ENTRY], text: "" } }
  for (let level = 1; level < levels; level++) output = { Batch: { entries: [{ ...READ_ENTRY, tool: "batch", output }], text: "" } }
  return output
}

describe("body fixtures", () => {
  const names = readdirSync(fixtures).filter((name) => BODY_FIXTURE.test(name))

  test("cover every family a body is drawn for", () => {
    expect(names.map((name) => name.slice("body-".length, -".json".length)).sort()).toEqual(["batch", "code", "edit", "mcp", "media", "read", "search", "shell", "task"])
  })

  test.each(names)("%s parses as a tool output and draws its own body", (name) => {
    const output = toolOutputSchema.parse(JSON.parse(readFileSync(new URL(name, fixtures), "utf8")).output)
    const container = mount(<OutputBody output={output} scope={name} />)

    expect(container.querySelector("[data-card-kind]")?.getAttribute("aria-label")).toBe(bodyOf(Object.keys(output)[0]).label)
    expect(container.textContent).not.toContain("[object Object]")
  })
})

describe("bodies", () => {
  test("a read links its file at the line it starts and says the range it covers", () => {
    const container = body("read")

    expect(container.querySelector("a")?.getAttribute("href")).toBe("?file=src%2Fchat%2Fclock.ts%3A12")
    expect(container.textContent).toContain("Lines 12–15 of 88")
  })

  test("a search counts its matches and marks what the pattern found on matching lines only", () => {
    const container = body("search", { pattern: "(?i)FOLLOW" })

    expect(container.querySelector('[data-testid="search-counts"]')?.textContent).toBe("3 matches in 2 files")
    expect([...container.querySelectorAll("mark")].map((mark) => mark.textContent)).toEqual(["follow", "Follow", "Follow", "Follow", "follow", "Follow", "follow"])
    expect(container.querySelector('[data-hit="false"] mark')).toBeNull()
  })

  test("a search whose pattern this page cannot read still lists its lines unmarked", () => {
    const container = body("search", { pattern: "(?P<name>follow" })

    expect(container.querySelectorAll('[data-hit="true"]')).toHaveLength(3)
    expect(container.querySelector("mark")).toBeNull()
  })

  test.each<[string, string, string]>([
    ["repeats, even on a line it matches at once", "(a+)+$", "a".repeat(BACKTRACKING_RUN)],
    ["can backtrack without end", "(a+)+$", `${"a".repeat(BACKTRACKING_RUN)}!`],
    ["is literal but the line is too long to read", "a", "a".repeat(MAX_MARKED_LINE + 1)],
  ])("a search whose pattern %s lists its lines unmarked, promptly", (_name, pattern, text) => {
    const started = performance.now()
    const container = mount(<OutputBody output={grep([[{ line_nr: 1, text, is_match: true }]])} scope="grep" input={{ pattern }} />)

    expect(performance.now() - started).toBeLessThan(PROMPT_MS)
    expect(container.querySelector('[data-hit="true"]')?.textContent).toContain(text)
    expect(container.querySelector("mark")).toBeNull()
  })

  test("answers show each question with its options, the picks marked, a typed answer, none, and the note", () => {
    const input = { questions: [{ question: "Which region?", header: "Region", options: [{ label: "eu", description: "" }, { label: "us", description: "" }] }, { question: "Release name?", header: "Release", options: [] }, { question: "Anything else?", header: "Extra", options: [] }] }
    const output: ToolOutput = { Answers: { answers: [{ header: "Region", labels: ["us"] }, { header: "Release", labels: ["Aurora"] }, { header: "Extra", labels: [] }], note: ANSWER_NOTE } }
    const container = mount(<OutputBody output={output} scope="answers" input={input} />)
    const questions = [...container.querySelectorAll('[data-testid="answered-question"]')]
    const marks = (question: Element) => [...question.querySelectorAll("[data-picked]")].map((option) => [option.textContent, option.querySelector('[role="img"]')?.getAttribute("aria-label")])

    expect(questions.map((question) => question.querySelector("p")?.textContent)).toEqual(["Region", "Release", "Extra"])
    expect(questions[0].textContent).toContain("Which region?")
    expect(marks(questions[0])).toEqual([["eu", NOT_PICKED], ["us", PICKED]])
    expect(marks(questions[1])).toEqual([["Aurora", PICKED]])
    expect(questions[2].textContent).toContain(NO_ANSWER)
    expect(container.textContent?.endsWith(ANSWER_NOTE)).toBe(true)
  })

  test("a search marks a bounded number of matches in a line and of lines in a body", () => {
    const line = (line_nr: number) => ({ line_nr, text: "x ".repeat(MAX_MARKS_PER_LINE * 2), is_match: true })
    const groups = Array.from({ length: Math.ceil((MAX_MARKED_LINES + 1) / PAGE_ENTRIES) }, (_, group) => Array.from({ length: PAGE_ENTRIES }, (_, index) => line(group * PAGE_ENTRIES + index)))
    const container = mount(<OutputBody output={grep(groups)} scope="grep" input={{ pattern: "x" }} />)
    const lines = [...container.querySelectorAll('[data-hit="true"]')]

    expect(lines.length).toBeGreaterThan(MAX_MARKED_LINES)
    expect(lines[0].querySelectorAll("mark")).toHaveLength(MAX_MARKS_PER_LINE)
    expect(lines.filter((element) => element.querySelector("mark"))).toHaveLength(MAX_MARKED_LINES)
  })

  test("a filtered shell's saving names its exact sizes and filters on request, apart from billed tokens", async () => {
    const container = body("shell")

    await act(async () => container.querySelector<HTMLElement>('[data-testid="shell-reduction"]')!.click())
    const details = document.querySelector('[data-testid="shell-reduction-details"]')

    expect(details?.querySelector("p")?.textContent).toBe(OUTPUT_REDUCTION)
    expect([...details!.querySelectorAll("dt, dd")].map((cell) => cell.textContent)).toEqual([REDUCTION_LABELS.printed, "2,144", REDUCTION_LABELS.read, "536", REDUCTION_LABELS.filters, "cargo"])
  })

  test.each([
    [2144, 536, "75%"],
    [3, 2, "33%"],
    [98_765_432_109, 1, "99%"],
    [100, 0, "100%"],
    [0, 0, "0%"],
  ])("a shell filtered from %d bytes to %d reads %s smaller", (unfiltered, filtered, saved) => {
    expect(filteredLine({ stages: [], unfiltered_utf8_bytes: unfiltered, filtered_utf8_bytes: filtered })).toBe(`Filtered · ${saved} smaller`)
  })

  test("a filtered shell shows what the model read, the saving, and the raw stdout and stderr apart on request", () => {
    const container = body("shell")

    expect(container.textContent).not.toContain(EXIT)
    expect(container.textContent).toContain("crates/web")
    expect(container.querySelector('[data-testid="shell-filtered"]')?.textContent).toContain("Filtered · 75% smaller")
    expect(container.textContent).toContain("[shell status: exit code 101]")
    expect(container.querySelector(`[aria-label="${STDERR}"]`)).toBeNull()

    act(() => button(container, SHOW_RAW).click())

    expect(container.querySelector(`[aria-label="${STDERR}"]`)?.textContent).toContain("error: test failed")
    expect(container.textContent).toContain("running 28 tests")
    expect(container.textContent).not.toContain("[shell status")
    expect(button(container, SHOW_FILTERED)).toBeDefined()
  })

  test("a shell loaded after its header says how it exited, in the header's warning tone and never twice", () => {
    const { Shell } = fixture("shell").output as Extract<ToolOutput, { Shell: unknown }>
    const container = mount(
      <ExitInHeader value={false}>
        <OutputBody output={{ Shell }} scope="loaded" />
      </ExitInHeader>
    )

    expect(container.querySelector(".tool-exit")?.textContent).toBe(EXIT)
    expect(container.textContent?.split(EXIT)).toHaveLength(2)
  })

  test("a shell whose output the server cut says how much of each stream shows, and a command stopped for printing too much says so", () => {
    const { Shell } = fixture("shell").output as Extract<ToolOutput, { Shell: unknown }>
    const cut = { ...Shell, filter: null, stdout_preview_truncated: true, stdout_utf8_bytes: PRINTED_BYTES, output_limit_exceeded: true }
    const container = mount(<OutputBody output={{ Shell: cut }} scope="cut" />)

    const captions = [...container.querySelectorAll(".tool-caption")].map((caption) => caption.textContent)
    expect(captions).toContain(cutLine("stdout", cut.stdout, PRINTED_BYTES, true)!)
    expect(captions).toContain(OUTPUT_LIMIT)
    expect(captions.filter((caption) => caption?.startsWith(`${STDERR} cut`))).toEqual([])
  })

  test("a snippet shows its source, each host call as a row, what it printed and the value it returned as a tree", () => {
    const container = body("code")
    const rows = [...container.querySelectorAll<HTMLElement>('[data-testid="nested-call"]')]

    expect(container.querySelector("pre code")?.textContent).toContain("await glob(")
    expect(rows.map((row) => row.dataset.status)).toEqual(["succeeded", "succeeded", "failed"])
    expect(rows[2].textContent).toContain("Refused")
    expect(container.textContent).toContain(PRINTED)
    expect(container.textContent).toContain(RETURNED)
    expect(container.querySelector('[data-testid="json-tree"]')?.textContent).toContain('"Wheel capture in tool windows"')
  })

  test("a host call opens to its own output through the same body as any call", () => {
    const container = body("code")
    const issues = container.querySelectorAll<HTMLElement>('[data-testid="nested-call"]')[1]

    act(() => issues.querySelector("button")!.click())

    expect(issues.querySelector('[data-card-kind="Mcp"]')?.textContent).toContain("2 open issues")
  })

  test("a batch draws each entry as a row, opens the ones that changed something or whose arguments the response changed, and leaves keys it does not know alone", () => {
    const container = body("batch")
    const rows = [...container.querySelector('[data-card-kind="Batch"]')!.querySelectorAll<HTMLElement>(':scope > .tool-nested > [data-testid="nested-call"]')]

    expect(rows.map((row) => row.dataset.tool)).toEqual(["file_read", "shell", "batch"])
    expect(rows.map((row) => row.querySelector(".tool-body") !== null)).toEqual([false, true, true])
    expect(rows[1].querySelector("pre code")?.textContent).toContain("cargo fmt --check")
    expect(container.textContent).not.toContain("early")
  })

  test.each<[string, boolean, ToolOutput]>([
    ["a picture it made", true, fixture("media").output],
    ["a todo list", true, { TodoList: [{ content: "Open the list", status: "pending", priority: "medium" }] }],
    ["text it read", false, { Plain: { text: "deepest" } }],
  ])("a call inside a batch that returned %s shows it open: %p", (name, open, output) => {
    const container = mount(<OutputBody output={{ Batch: { entries: [{ ...READ_ENTRY, effect: "read_only", output }], text: "" } }} scope={`shown-${name}`} />)

    expect(container.querySelector('[data-testid="nested-call"] .tool-body') !== null).toBe(open)
  })

  test("a viewed image is captioned with its name, size and note, the full path and tool text in its title", () => {
    const path = "/tmp/test results/shot.png"
    const text = `[image: ${path} 66KB 1440x420, downscaled from 2880x840]`
    const output: ToolOutput = { Image: { source: { type: "base64", media_type: "image/png", data: "aGVsbG8=" }, text } }
    const caption = mount(<OutputBody output={output} scope="caption" input={{ path }} />).querySelector("figcaption")!

    expect(caption.className).toBe("tool-caption")
    expect(caption.textContent).toBe("shot.png · 1440×420 · 66 KB, downscaled from 2880×840")
    expect(caption.querySelector("[title]")?.getAttribute("title")).toBe(`${path}\n${text}`)
  })

  test("a saved image keeps the tool's text in its caption's title and shows its notes beneath", () => {
    const path = "out/art.png"
    const note = "Not honoured: size 4096x4096."
    const text = `Generated image saved to out/art.png. ${note} Call view_image on it to see the result.`
    const output: ToolOutput = { SavedImage: { path, text, media: { sha256: "a".repeat(64), bytes: 2 * 1024 * 1024, width: 1024, height: 768 } } }
    const caption = mount(<OutputBody output={output} scope="saved-caption" />).querySelector("figcaption")!
    const line = caption.querySelector("[title]")!

    expect(line.textContent).toBe("art.png · 1024×768 · 2.0 MB")
    expect(line.getAttribute("title")).toBe(`${path}\n${text}`)
    expect(caption.lastElementChild?.textContent).toBe(note)
  })

  test("a call inside a batch reads with the verb the registry gives the same call at the top", () => {
    const read = body("batch").querySelector('[data-testid="nested-call"][data-tool="file_read"]')

    expect(read?.querySelector(".tool-verb")?.textContent).toBe(toolEntry(undefined, "file_read").verbs!.past)
  })

  test("batch entries with provenance a later server sends still parse", () => {
    const entry = { ...READ_ENTRY, provenance: "sideways", revised: "yes" }

    expect(toolOutputSchema.safeParse({ Batch: { entries: [entry], text: "" } }).success).toBe(true)
  })

  test("calls nest through the same rows down to the cap, and say so there", () => {
    const container = mount(<OutputBody output={nested(MAX_NESTING + 2)} scope="deep" />)

    expect(container.querySelectorAll('[data-card-kind="Batch"]')).toHaveLength(MAX_NESTING + 1)
    expect(container.textContent).toContain(TOO_DEEP)
    expect(container.textContent).not.toContain("deepest")
  })

  test("a long batch shows a page of rows and the rest on request", () => {
    const extra = 5
    const entries = Array.from({ length: PAGE_ENTRIES + extra }, (_, index) => ({ ...READ_ENTRY, effect: "read_only" as const, summary: `${index}.rs` }))
    const container = mount(<OutputBody output={{ Batch: { entries, text: "" } }} scope="long" />)

    expect(container.querySelectorAll('[data-testid="nested-call"]')).toHaveLength(PAGE_ENTRIES)
    act(() => button(container, `Show more · ${extra} remaining`).click())
    expect(container.querySelectorAll('[data-testid="nested-call"]')).toHaveLength(PAGE_ENTRIES + extra)
  })

  test("a proposed patch is drawn as text and never sent to the server to diff", () => {
    const { output } = fixture("edit")
    let asked = 0
    const container = mount(
      <ServicesContext value={{ editDiff: async () => (asked++, null) }}>
        <LiveOutput value>
          <OutputBody output={output} scope="edit" />
        </LiveOutput>
      </ServicesContext>
    )

    expect(asked).toBe(0)

    expect(container.querySelector(".tool-change")?.getAttribute("data-state")).toBe("proposed")
    expect(container.querySelector('[data-kind="added"]')?.textContent).toBe("+export const answer = 42")
  })

  test.each<[string, string, string]>([
    ["whose summary is a patch counts the lines it adds and removes", "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@\n-old\n+new", "src/main.rs+1−1"],
    ["whose summary has no hunk shows no counts rather than nothing changed", "1 replacement", "src/main.rs"],
  ])("a written diff %s", (_name, summary, roster) => {
    const container = mount(
      <ServicesContext value={{ editDiff: async () => null }}>
        <OutputBody output={{ Diff: { path: "src/main.rs", before: "old\n", after: "new\n", summary } }} scope={`counts-${roster}`} />
      </ServicesContext>
    )

    expect(container.querySelector(".tool-change-roster")?.textContent).toBe(roster)
  })

  test("an MCP result reads its text as markdown, links its resources and shows structured content as a tree", () => {
    const container = body("mcp")

    expect(container.querySelector("strong")?.textContent).toBe("Wheel capture in tool windows")
    expect(container.querySelector('a[href="https://github.com/caudra/caudra/issues/12"]')?.className).toBe(LINK_STYLE)
    expect(container.querySelector('[data-testid="json-tree"]')?.textContent).toContain('"open"')
  })

  test("a task list names each task and its result", () => {
    const container = body("task")

    expect(container.textContent).toContain("Review the diff")
    expect(container.textContent).toContain("No blocking issues.")
  })

  test("a JSON tree cuts a long string to a summary and shows it whole on request", () => {
    const long = "x".repeat(SUMMARY_CHARS * 4)
    const container = mount(<JsonTree value={{ long }} />)

    expect(container.textContent).not.toContain(long)
    act(() => button(container, showWhole(JSON.stringify(long).length)).click())
    expect(container.textContent).toContain(long)
  })

  test("a JSON tree shows a page of each level's keys and the rest on request, outside the list", () => {
    const extra = 3
    const container = mount(<JsonTree value={Object.fromEntries(Array.from({ length: PAGE_ENTRIES + extra }, (_, index) => [`k${index}`, index]))} />)
    const more = button(container, `Show more · ${extra} remaining`)

    expect(container.querySelectorAll(".json-level > li")).toHaveLength(PAGE_ENTRIES)
    expect(more.parentElement?.tagName).not.toBe("UL")
    act(() => more.click())
    expect(container.querySelectorAll(".json-level > li")).toHaveLength(PAGE_ENTRIES + extra)
  })

  test.each<[string, unknown, string]>([
    ["text", "plain words", "plain words"],
    ["an object with text", { text: "readable", extra: 1 }, "readable"],
  ])("an unknown output with %s reads as its text", (_name, value, text) => {
    const container = mount(<FallbackBody value={value} />)

    expect(container.textContent).toBe(text)
    expect(container.querySelector('[data-testid="json-tree"]')).toBeNull()
  })

  test("an unknown kind takes the generic body, and a nested value no schema knows reads as a JSON tree", () => {
    const container = mount(<FallbackBody value={{ NewVariant: { rows: [1, 2] } }} />)

    expect(bodyOf("NewVariant")).toMatchObject({ label: "Tool output" })
    expect(container.querySelector('[data-testid="json-tree"]')?.textContent).toContain("NewVariant")
  })
})

describe("a call's body", () => {
  const EDIT_ID = "edit"
  const edit = fixture("edit")
  const BEFORE = 'export const question = "life"\nexport const answer = 41\n'
  const AFTER = 'export const question = "life"\nexport const answer = 42\n'
  const call = (status: "pending" | "completed" | "failed", meta: object): ChatEvent => ({
    type: "update",
    update: { sessionUpdate: status === "pending" ? "tool_call" : "tool_call_update", toolCallId: EDIT_ID, title: "src/answer.ts", status, _meta: { caudra: meta } },
  })

  test("a proposed diff becomes the applied one in the same node, never empty in between", async () => {
    const drafted = reduce(emptySession("s", null), [call("pending", { toolName: "file_edit", card: edit.card, preview: edit.preview, stage: "drafting" })])
    const live = liveTranscript(drafted)
    const container = mount(
      <TranscriptContext value={live.source}>
        <ToolRow id={`tool:${EDIT_ID}`} />
      </TranscriptContext>
    )
    const output = container.querySelector('[data-card-kind="Patch"]')
    const change = container.querySelector(".tool-change")
    expect(change?.getAttribute("data-state")).toBe("proposed")

    act(() => live.set(reduce(drafted, [call("completed", { output: edit.output })])))

    expect(container.querySelector('[data-card-kind="Patch"]')).toBe(output)
    expect(container.querySelector(".tool-change")).toBe(change)
    expect(change?.getAttribute("data-state")).toBe("applied")
    expect(change?.querySelector('[data-kind="added"]')).not.toBeNull()
  })

  test("a proposed patch stays as it is, never pending, until the server's view of the written file replaces it in the same node", async () => {
    const [file] = (edit.output as Extract<ToolOutput, { Patch: unknown }>).Patch.files
    const written = { Diff: { path: `/repo/${file.path}`, before: BEFORE, after: AFTER, summary: file.patch } }
    let answer: (view: ChangeView) => void = () => {}
    const editDiff = () => new Promise<ChangeView | null>((resolve) => (answer = resolve))
    const drafted = reduce(emptySession("s", null), [call("pending", { toolName: "file_edit", card: edit.card, preview: edit.preview, stage: "drafting" })])
    const live = liveTranscript(drafted)
    const container = mount(
      <ServicesContext value={{ editDiff }}>
        <TranscriptContext value={live.source}>
          <ToolRow id={`tool:${EDIT_ID}`} />
        </TranscriptContext>
      </ServicesContext>
    )
    const change = container.querySelector(".tool-change")
    const named = change?.querySelector(".tool-change-roster a")?.textContent

    act(() => live.set(reduce(drafted, [call("completed", { output: written })])))

    expect(container.querySelector(".tool-change")).toBe(change)
    expect(change?.querySelector(".tool-change-roster a")?.textContent).toBe(named!)
    expect(change?.getAttribute("data-state")).toBe("applied")
    expect(change?.querySelector('[role="status"]')).toBeNull()
    expect([...(change?.querySelectorAll(".tool-patch > div") ?? [])].map((line) => line.textContent)).toEqual(file.patch.split("\n"))
    expect(change?.querySelector(".tool-change-roster")?.textContent).toContain(`+${file.additions}−${file.deletions}`)

    await act(async () => answer({ before: EDIT.old, after: EDIT.next, structure: EDIT.structure }))

    expect(container.querySelector(".tool-change")).toBe(change)
    expect(change?.querySelector(".tool-patch")).toBeNull()
    expect(change?.querySelector('[data-testid="change-diff"]')).not.toBeNull()
  })

  test.each<[string, "completed" | "failed", object]>([
    ["failed", "failed", {}],
    ["failed after it returned a patch", "failed", { output: edit.output }],
    ["was cancelled", "failed", { outcome: "cancelled" }],
    ["settled with only its preview", "completed", {}],
  ])("a write that %s keeps its proposed patch and says it was not applied", (_name, status, meta) => {
    const drafted = reduce(emptySession("s", null), [call("pending", { toolName: "file_edit", card: edit.card, preview: edit.preview, stage: "drafting" })])
    const live = liveTranscript(drafted)
    const container = mount(
      <TranscriptContext value={live.source}>
        <ToolRow id={`tool:${EDIT_ID}`} />
      </TranscriptContext>
    )

    act(() => live.set(reduce(drafted, [call(status, meta)])))

    const change = container.querySelector(".tool-change")
    expect(change?.getAttribute("data-state")).toBe("proposed")
    expect(change?.querySelector(".tool-change-state")?.textContent).toBe(NOT_APPLIED)
    expect(change?.querySelector('[data-kind="added"]')).not.toBeNull()
  })

  describe("a patch the host says it did not write", () => {
    const patch = (edit.output as Extract<ToolOutput, { Patch: unknown }>).Patch
    const verbs = edit.card!.verbs!
    const row = (applied: boolean | undefined) => {
      let asked = 0
      const session = reduce(emptySession("s", null), [call("completed", { toolName: "file_edit", card: edit.card, output: { Patch: { ...patch, applied } } })])
      const container = mount(
        <ServicesContext value={{ editDiff: async () => (asked++, null) }}>
          <TranscriptContext value={liveTranscript(session).source}>
            <ToolRow id={`tool:${EDIT_ID}`} />
          </TranscriptContext>
        </ServicesContext>
      )
      return { container, asked: () => asked }
    }

    test("reads as an edit asked for, in the warning tone, and keeps its patch to read", () => {
      const { container, asked } = row(false)
      const header = container.querySelector(".tool-header")!
      const change = container.querySelector(".tool-change")

      expect(header.getAttribute("data-tone")).toBe("warning")
      expect(header.querySelector(".tool-verb")?.textContent).toBe(verbs.plain)
      expect(header.querySelector(".tool-qualifier")?.textContent).toBe(NOT_APPLIED)
      expect(container.querySelector('[data-testid="nothing-written"]')?.textContent).toBe(NOTHING_WRITTEN)
      expect(change?.getAttribute("data-state")).toBe("proposed")
      expect(change?.querySelector(".tool-change-state")?.textContent).toBe(NOT_APPLIED)
      expect(change?.querySelector('[data-kind="added"]')).not.toBeNull()
      expect(asked()).toBe(0)
    })

    test.each([true, undefined])("with applied %p reads as the edit it made", (applied) => {
      const { container } = row(applied)
      const header = container.querySelector(".tool-header")!

      expect(header.getAttribute("data-tone")).toBeNull()
      expect(header.querySelector(".tool-verb")?.textContent).toBe(verbs.past)
      expect(container.querySelector(".tool-change")?.getAttribute("data-state")).toBe("applied")
      expect(container.querySelector('[data-testid="nothing-written"]')).toBeNull()
    })

    test("inside a batch reads the same, from the child's own output", () => {
      const entry: BatchEntry = { tool: "file_edit", effect: "mutating", summary: "src/answer.ts", status: "Success", output: { Patch: { ...patch, applied: false } } }
      const container = mount(<OutputBody output={{ Batch: { entries: [entry, { ...entry, summary: "src/landed.ts", output: edit.output }], text: "" } }} scope="unwritten-batch" />)
      const [unwritten, landed] = [...container.querySelectorAll<HTMLElement>('[data-testid="nested-call"]')]

      expect(unwritten.querySelector(".tool-header")?.getAttribute("data-tone")).toBe("warning")
      expect(unwritten.querySelector(".tool-verb")?.textContent).toBe(verbs.plain)
      expect(unwritten.querySelector(".tool-change")?.getAttribute("data-state")).toBe("proposed")
      expect(landed.querySelector(".tool-header")?.getAttribute("data-tone")).toBeNull()
      expect(landed.querySelector(".tool-change")?.getAttribute("data-state")).toBe("applied")
    })

    test("parses where a strict schema would have dropped the whole call", () => {
      expect(toolOutputSchema.safeParse({ Patch: { ...patch, applied: false } }).success).toBe(true)
    })
  })

  test("a settled call with a file offers Open full as its own link once the chevron opens the body", () => {
    const read = fixture("read")
    const session = reduce(emptySession("s", null), [
      { type: "update", update: { sessionUpdate: "tool_call", toolCallId: "r", title: "clock.ts", status: "completed", _meta: { caudra: { ...read, card: { ...read.card, collapsed: false, row: false } } } } },
    ])
    const container = mount(
      <TranscriptContext value={liveTranscript(session).source}>
        <ToolRow id="tool:r" />
      </TranscriptContext>
    )
    const open = () => [...container.querySelectorAll("a")].find((link) => link.textContent === OPEN_FULL)

    expect(open()).toBeUndefined()
    act(() => container.querySelector<HTMLButtonElement>(".tool-toggle")!.click())
    expect(open()?.getAttribute("href")).toBe("?file=src%2Fchat%2Fclock.ts%3A12")
  })
})
