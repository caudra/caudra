import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import fixture from "../../../../caudra-ui/testdata/review.json"
import { compileReview, parseReview, reviewParts, selectedPassage, type CompiledNote, type ReviewNote, type ReviewSource } from "@/chat/review"
import { ReviewPanel, PendingReview } from "#web/chat/review-panel"
import { ReviewCard } from "#web/chat/review-card"
import { reviewSources } from "#web/chat/review-sources"
import { toolOutputText } from "@/chat/tools/model"
import { SESSION_BOUNDARY } from "@/acp/controls"
import type { ToolItem } from "@/chat/types"
import { Attachments } from "#web/composer/attachments"
import { MAX_ATTACHMENTS, promptBlocks, promptLabel, textAttachment } from "@/composer/draft"
import { StoreContext } from "@/store"
import { opened, SESSION, until } from "#web/test/owner-agent"

const SOURCE: ReviewSource = { key: "reply", label: "assistant reply", text: "**First** line  \n- Second line\nThird line" }
const COMMENT = "Explain this claim."
const NOTE: ReviewNote = { id: "note-1", source: SOURCE, label: SOURCE.label, ...selectedPassage(SOURCE.text, 0, 1), comment: COMMENT }
const TOOL: ToolItem = { type: "tool", key: "tool:1", id: "1", early: null, call: { title: "shell", toolName: "shell", kind: "execute", execution: "succeeded", wire: { status: "completed", stage: null }, provenance: "ordinary", content: [], rawInput: { command: "pwd" }, rawOutput: "/project", subagentId: null } }
let root: Root | null = null
globalThis.IS_REACT_ACT_ENVIRONMENT = true
afterEach(() => { act(() => root?.unmount()); root = null; document.body.replaceChildren() })

test.each(fixture)("review compile matches shared fixture: $name", ({ notes, compiled }) => {
  expect(compileReview(notes as CompiledNote[])).toBe(compiled)
  if (notes.length) expect(parseReview(compiled)?.length).toBe(notes.length)
})

test("selection keeps markdown, orders a reverse range, and compile trims per line", () => {
  expect(selectedPassage(SOURCE.text, 1, 0)).toEqual({ quote: "**First** line  \n- Second line", range: [0, 1] })
  expect(compileReview([NOTE])).toContain("> **First** line\n> - Second line\n" + COMMENT)
  expect(parseReview(compileReview([NOTE]))).toEqual([{ label: SOURCE.label, quote: "**First** line\n- Second line", comment: COMMENT }])
})

test("review cards keep surrounding composer text and do not interpret fenced examples", () => {
  const block = compileReview([NOTE])
  expect(reviewParts(`Before\n${block}\nAfter`)).toEqual([{ text: "Before\n" }, { text: block, notes: parseReview(block)! }, { text: "\nAfter" }])
  const example = `\`\`\`text\n${block}\n\`\`\``
  expect(reviewParts(example)).toEqual([{ text: example }])
})

test("a note beginning with a quote still reaches the model verbatim", async () => {
  const [store] = await opened()
  const note = { ...NOTE, comment: "> This was also overstated." }
  store.getState().saveReviewNote(SESSION, note)
  store.getState().composeReview(SESSION)
  expect(promptBlocks(store.getState().drafts[SESSION])).toEqual([{ type: "text", text: compileReview([note]) }])
})

test.each(["ordinary prose", "<review>missing preamble</review>", "<review>\nAddress each note on my previous message.\n\n<note>\n> quote\n</note>\n</review>"])("does not hide invalid review text: %s", (text) => expect(parseReview(text)).toBeNull())

test("tool input and output are distinct, and deferred output uses only loaded text", () => {
  expect(reviewSources(TOOL, SESSION).map(({ label, text }) => ({ label, text }))).toEqual([{ label: "tool call", text: "pwd" }, { label: "tool result", text: "/project" }])
  const sources = reviewSources({ ...TOOL, call: { ...TOOL.call, rawOutput: null, content: [{ type: "content", content: { type: "text", text: "loaded excerpt" } }] } }, SESSION)
  expect(sources[1]).toMatchObject({ text: "loaded excerpt", limited: true })
})

test("shell review quotes printed lines while Copy output keeps the raw object", () => {
  const rawOutput = { stdout: "printed line\n", stderr: "diagnostic line\n", exitCode: 0 }
  const tool = { ...TOOL, call: { ...TOOL.call, rawOutput } }
  expect(reviewSources(tool, SESSION)[1].text).toBe("printed line\ndiagnostic line")
  expect(toolOutputText(tool.call)).toBe(JSON.stringify(rawOutput, null, 2))
  const content = [{ type: "content", content: { type: "text", text: "displayed text" } }] as const
  expect(reviewSources({ ...tool, call: { ...tool.call, content: [...content] } }, SESSION)[1].text).toBe("displayed text")
})

test("pending notes span rows, update in place, delete, then compose as a paste without sending", async () => {
  const [store, agent] = await opened()
  const state = store.getState()
  state.saveReviewNote(SESSION, NOTE)
  state.saveReviewNote(SESSION, { ...NOTE, id: "note-2", source: reviewSources(TOOL, SESSION)[1], label: "tool result", quote: "/project", range: [0, 0] })
  state.saveReviewNote(SESSION, { ...NOTE, comment: "Revised" })
  expect(store.getState().reviewNotes[SESSION]).toHaveLength(2)
  expect(store.getState().reviewNotes[SESSION][0].comment).toBe("Revised")
  state.deleteReviewNote(SESSION, "note-2")
  const raw = compileReview(store.getState().reviewNotes[SESSION])
  expect(state.composeReview(SESSION)).toBe(true)
  expect(store.getState().reviewNotes[SESSION]).toBeUndefined()
  const draft = store.getState().drafts[SESSION]
  expect(draft.text).toBe("")
  expect(draft.attachments).toHaveLength(1)
  expect(draft.attachments[0]).toMatchObject({ kind: "text", text: raw })
  expect(promptBlocks(draft)).toEqual([{ type: "text", text: raw }])
  expect(promptLabel(draft)).toBe(raw)
  expect(agent.requests("session/prompt")).toEqual([])
})

test.each(["close", "remove", "sign out"])("pending review clears on %s", async (kind) => {
  const [store] = await opened()
  store.getState().saveReviewNote(SESSION, NOTE)
  if (kind === "close") store.setState({ sessions: { ...store.getState().sessions, [SESSION]: { ...store.getState().sessions[SESSION], readiness: "closed" } } })
  if (kind === "remove") store.setState({ sessions: {} })
  if (kind === "sign out") store.setState({ connection: "signed-out" })
  expect(store.getState().reviewNotes[SESSION]).toBeUndefined()
})

test("pending notes survive pane, tab and home navigation until a transcript boundary resets them", async () => {
  const [store, agent] = await opened()
  store.getState().saveReviewNote(SESSION, NOTE)
  for (const activeSessionId of ["another-session", null, SESSION]) {
    store.setState({ activeSessionId })
    expect(store.getState().reviewNotes[SESSION]).toEqual([NOTE])
  }
  agent.push({ method: SESSION_BOUNDARY, params: { sessionId: SESSION, runId: null } })
  await until(() => store.getState().reviewNotes[SESSION] === undefined)
  expect(agent.requests("session/load")).toHaveLength(1)
})

test("refused composer insertion retains notes", async () => {
  const [store] = await opened()
  store.getState().saveReviewNote(SESSION, NOTE)
  store.getState().setDraft(SESSION, { text: "", attachments: Array.from({ length: MAX_ATTACHMENTS }, () => textAttachment("other paste")) })
  expect(store.getState().composeReview(SESSION)).toBe(false)
  expect(store.getState().reviewNotes[SESSION]).toEqual([NOTE])
})

test("keyboard selection, note editing, cancel and composer chip", async () => {
  const [store] = await opened()
  const host = document.createElement("div")
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root!.render(<StoreContext value={store}><ReviewPanel sessionId={SESSION} sources={[SOURCE]} close={() => undefined} /><PendingReview sessionId={SESSION} /></StoreContext>))
  const lines = document.querySelector<HTMLElement>('[aria-label="Source lines"]')!
  expect(lines.getAttribute("role")).toBe("listbox")
  expect(lines.getAttribute("aria-multiselectable")).toBe("true")
  const line = (index: number) => lines.querySelector<HTMLElement>(`[data-line="${index}"]`)!
  const point = async (index: number, type: string, options: PointerEventInit = {}) => act(async () => { line(index).dispatchEvent(new PointerEvent(type, { bubbles: true, button: 0, pointerType: "mouse", ...options })) })
  await point(2, "pointerdown")
  await point(1, "pointerover", { buttons: 1 })
  await point(1, "pointerup")
  expect([...document.querySelectorAll<HTMLElement>('.review-line[aria-selected="true"]')].map((row) => row.dataset.line)).toEqual(["1", "2"])
  expect(lines.getAttribute("aria-activedescendant")).toBe(line(1).id)
  await point(0, "pointerdown", { shiftKey: true })
  await point(0, "pointerup")
  expect(document.querySelectorAll('.review-line[data-selected="true"]')).toHaveLength(3)
  const key = async (target: HTMLElement, key: string, options: KeyboardEventInit = {}) => act(async () => { target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...options })) })
  await key(lines, "Home")
  await key(lines, "ArrowDown", { shiftKey: true })
  expect(document.querySelectorAll('.review-line[data-selected="true"]')).toHaveLength(2)
  expect(line(1).dataset.cursor).toBe("true")
  await key(lines, "Enter")
  const input = document.querySelector("textarea")!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, COMMENT)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await key(input, "Enter", { ctrlKey: true })
  expect(store.getState().reviewNotes[SESSION][0]).toMatchObject({ quote: NOTE.quote, comment: COMMENT, range: [0, 1] })
  expect(host.querySelector('[data-testid="pending-review"]')?.textContent).toContain("1 pending note")
  await act(async () => document.querySelector<HTMLElement>('[data-testid="review-mark"]')!.click())
  expect(document.querySelector("textarea")?.value).toBe(COMMENT)
  await key(document.querySelector("textarea")!, "Escape")
  expect(document.querySelector("textarea")).toBeNull()
  await key(lines, "s", { ctrlKey: true })
  const draft = store.getState().drafts[SESSION]
  await act(async () => root!.render(<StoreContext value={store}><Attachments sessionId={SESSION} attachments={draft.attachments} remove={() => undefined} annotate={() => undefined} inspect={() => undefined} /><ReviewCard notes={parseReview(promptLabel(draft))!} /></StoreContext>))
  expect(host.querySelectorAll('[data-testid="attachment-chip"]')).toHaveLength(1)
  expect(host.querySelector('[data-testid="review-card"]')?.textContent).toContain(COMMENT)
})
