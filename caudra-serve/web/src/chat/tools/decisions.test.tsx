import { afterEach, expect, jest, spyOn, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { structuredToolSchema, type CodeCall } from "@/acp/structured"
import { decisionChips } from "@/chat/decisions"
import { answerSummary, decisionAnswer, scoreLine } from "@/chat/tools/decision-answers"
import batch from "#web/chat/fixtures/structured/body-batch.json"
import { OutputBody } from "#web/chat/tools/bodies/output"
import { DecisionChips, HOVER_CLOSE_MS, HOVER_OPEN_MS } from "#web/chat/tools/decisions"
import { ToolView } from "#web/chat/tools/row"
import { ServicesContext } from "@/chat/transcript"
import type { Decision } from "@/chat/types"
import { runAt } from "@/test/transcript"

const base = { subject: "root", feature: "shell", label: "shell_effect", chip: "may write" }
const note: Decision = { ...base, state: "settled", tone: "loud", mode: "enforce", outcome: "acted", summary: "Shell can write", details: ["writes a file"], screening: "flagged" }
const quiet: Decision = { ...base, state: "quiet", chip: "no matches", details: [], took: 1200 }
const wait: Decision = { ...base, state: "pending", chip: "checking writes", since: 1000 }
globalThis.IS_REACT_ACT_ENVIRONMENT = true
let root: Root | undefined

function render(node: ReactNode, phone = false) {
  spyOn(window, "matchMedia").mockImplementation(query => ({ matches: phone, media: query, addEventListener() {}, removeEventListener() {} }) as unknown as MediaQueryList)
  const host = document.createElement("div")
  document.body.append(host)
  root = createRoot(host)
  act(() => root!.render(node))
  return host
}

afterEach(() => {
  act(() => root?.unmount())
  root = undefined
  document.body.replaceChildren()
  spyOn(window, "matchMedia").mockRestore()
})

test("only noted decisions count, in the loudest tone with the longest live clock", () => {
  const decisions = [quiet, wait, note, { ...wait, since: 500 }]
  expect(decisionChips(decisions, false)).toEqual([{ words: "3 decisions", tone: "loud", since: 500 }])
  const host = render(<DecisionChips decisions={decisions} />)
  expect(host.querySelector('[data-tone="loud"]')?.textContent).toContain("◆ 3 decisions")
})

test("a waiting chip has a spinner, ellipsis and clock outside the settle announcements", () => {
  const host = render(<DecisionChips decisions={[wait, quiet]} />)
  expect(host.querySelector("button")?.textContent).toContain("checking writes…")
  expect(host.querySelector(".tool-spinner")).not.toBeNull()
  expect(host.querySelector("time")).not.toBeNull()
  expect(host.querySelector("[aria-live]")?.textContent).toBe("shell_effect: no matches. ")
  expect(host.querySelector("[aria-live] time")).toBeNull()
})

test("all quiet shows one checked chip timed by the longest wait", () => {
  const host = render(<DecisionChips decisions={[quiet, { ...quiet, took: 100 }]} />)
  expect(host.querySelector('[data-tone="quiet"]')?.textContent).toBe("◆ checked 1.2s")
})

test("a decision under a second says its time in its details alone", async () => {
  const host = render(<DecisionChips decisions={[{ ...quiet, took: 40 }]} />)
  expect(host.querySelector('[data-tone="quiet"]')?.textContent).toBe("◆ checked")
  await act(async () => host.querySelector<HTMLButtonElement>("button")!.click())
  expect(document.querySelector(".decision-detail-time")?.textContent).toBe("<0.1s")
})

test("the decision button opens the verdict without opening the folded tool", async () => {
  const host = render(<ToolView item={{ type: "tool", id: "root", key: "tool:decision-test", early: null, decisions: [note], call: { ...runAt("completed"), title: "read", toolName: "file_read", kind: null, content: [], rawInput: null, rawOutput: null, subagentId: null } }} />)
  const button = host.querySelector<HTMLButtonElement>(".decision-chips")!
  const fold = host.querySelector(".tool-toggle")!
  expect(fold.getAttribute("aria-expanded")).toBe("false")
  expect(button.getAttribute("aria-haspopup")).toBe("dialog")
  expect(button.getAttribute("aria-label")).toBe("1 decision: may write")
  await act(async () => button.click())
  expect(button.getAttribute("aria-expanded")).toBe("true")
  expect(fold.getAttribute("aria-expanded")).toBe("false")
  expect(document.querySelector('[role="dialog"]')?.textContent).toContain("screening flagged")
})

test("a phone counts even one decision and opens the bottom sheet", async () => {
  const host = render(<DecisionChips decisions={[note]} />, true)
  const button = host.querySelector("button")!
  expect(button.textContent).toBe("◆ 1 decision")
  await act(async () => button.click())
  expect(document.querySelector('[data-slot="sheet-content"][data-side="bottom"]')?.textContent).toContain("writes a file")
})

test("a batch header and its child rows draw only their own chips", () => {
  const decisions = [quiet, { ...note, subject: "root:1" }]
  const host = render(<ToolView item={{ type: "tool", id: "root", key: "tool:batch-decisions", early: null, decisions, call: { ...runAt("completed"), title: "Check", toolName: "batch", kind: null, structured: structuredToolSchema.parse(batch), content: [], rawInput: null, rawOutput: null, subagentId: null } }} />)
  expect(host.querySelector(".tool > .tool-header .decision-chips")?.textContent).toContain("checked")
  const fold = host.querySelector<HTMLButtonElement>(".tool-toggle")!
  if (fold.getAttribute("aria-expanded") === "false") act(() => fold.click())
  const children = host.querySelectorAll('[data-testid="nested-call"]')
  expect(children[0].querySelector(".decision-chips")).toBeNull()
  expect(children[1].querySelector(".decision-chips")?.textContent).toContain("◆ may write")
})

test("a session hiding decisions renders no button", () => {
  const host = render(<ServicesContext value={{ showDecisions: false }}><DecisionChips decisions={[wait, note]} /></ServicesContext>)
  expect(host.childElementCount).toBe(0)
})

const SCORED = "0.79  3180+1 peer-mail-screening.md  named"
const MISSED = "0.56  1692+1 screening-failure-ux.md  below 0.75"

test.each<[string, ReturnType<typeof scoreLine>]>([
  [SCORED, { score: 0.79, label: "3180+1 peer-mail-screening.md", verdict: "named", missed: false }],
  [MISSED, { score: 0.56, label: "1692+1 screening-failure-ux.md", verdict: "below 0.75", missed: true }],
  ["0.40  src/lib.rs", { score: 0.4, label: "src/lib.rs", verdict: null, missed: false }],
  ["threshold 0.50", null],
  ["1.50  too likely  named", null],
  ["1.00  injection, 1.00  addressed_to_agent  in chunk 1 of 1", null],
])("the detail line %p reads as %p", (line, scored) => {
  expect(scoreLine(line)).toEqual(scored)
})

function pointer(target: Element, type: "pointerover" | "pointerout") {
  act(() => target.dispatchEvent(new PointerEvent(type, { pointerType: "mouse", bubbles: true })))
}

test("resting the mouse on the chips opens their details as bars, and leaving closes them", () => {
  jest.useFakeTimers()
  try {
    const host = render(<DecisionChips decisions={[{ ...note, details: [SCORED, MISSED, "plain"] }]} />)
    const button = host.querySelector<HTMLButtonElement>(".decision-chips")!
    pointer(button, "pointerover")
    act(() => jest.advanceTimersByTime(HOVER_OPEN_MS))
    const dialog = document.querySelector('[role="dialog"]')!
    expect(dialog.querySelectorAll(".decision-scored")).toHaveLength(2)
    expect(dialog.querySelector(".decision-scored[data-missed] .decision-tag")?.textContent).toBe("below 0.75")
    expect(dialog.querySelector(".decision-scored:not([data-missed]) .decision-meter[data-bright]")).not.toBeNull()
    expect(dialog.querySelector(".decision-line")?.textContent).toBe("plain")
    pointer(button, "pointerout")
    act(() => jest.advanceTimersByTime(HOVER_CLOSE_MS))
    expect(document.querySelector('[role="dialog"]')).toBeNull()
  } finally {
    jest.useRealTimers()
  }
})

test("a click on chips the mouse opened keeps their details open after it leaves", () => {
  jest.useFakeTimers()
  try {
    const host = render(<DecisionChips decisions={[note]} />)
    const button = host.querySelector<HTMLButtonElement>(".decision-chips")!
    pointer(button, "pointerover")
    act(() => jest.advanceTimersByTime(HOVER_OPEN_MS))
    act(() => button.click())
    pointer(button, "pointerout")
    act(() => jest.advanceTimersByTime(HOVER_CLOSE_MS))
    expect(button.getAttribute("aria-expanded")).toBe("true")
  } finally {
    jest.useRealTimers()
  }
})

const DECIDE_INPUT: CodeCall["input"] = {
  input: { body: "crash at startup" },
  questions: [
    { type: "score", name: "severity", instructions: { question: "How severe is it?", focus: "impact" }, levels: ["cosmetic", { label: "blocking", description: "no workaround" }] },
    { type: "predicate", name: "bug", instructions: "Is it a bug?" },
  ],
}
const DECIDE_ANSWER = {
  model: "judge",
  answers: [
    { type: "score", name: "severity", score: 0.8, confidence: 0.9, probabilities: [{ value: 0, label: "cosmetic", probability: 0.2 }, { value: 1, label: "blocking", probability: 0.8 }] },
    { type: "predicate", name: "bug", probability: 0.55 },
  ],
  by_name: {},
}
const RERANK_INPUT: CodeCall["input"] = { query: "crashes", candidates: [{ name: "boot.rs", description: "startup" }, "panic.rs", { size: 3 }], threshold: 0.5 }
const RERANK_ANSWER = [{ index: 1, score: 0.9 }, { index: 0, score: 0.4 }]

function hostCall(helper: "decide" | "rerank", input: CodeCall["input"], answer: unknown): CodeCall {
  return { server: "decisions", tool: helper, helper, input, status: "success", output: { blocks: [{ kind: "text", text: JSON.stringify(answer) }] } }
}

test.each([
  ["decide", DECIDE_INPUT, DECIDE_ANSWER, "severity blocking 80.0% · bug yes 55.0%"],
  ["rerank", RERANK_INPUT, RERANK_ANSWER, "Kept 2 of 3 · panic.rs 90.0%"],
] as const)("a snippet's %s call sums up its answer", (helper, input, answer, summary) => {
  const read = decisionAnswer(hostCall(helper, input, answer))
  expect(read && answerSummary(read)).toBe(summary)
})

test.each([
  ["another host call", { ...hostCall("decide", DECIDE_INPUT, DECIDE_ANSWER), helper: undefined }],
  ["an answer of another shape", hostCall("decide", DECIDE_INPUT, { answers: [{ type: "noul", name: "x" }] })],
  ["a rerank naming a candidate it was not given", hostCall("rerank", RERANK_INPUT, [{ index: 3, score: 0.9 }])],
])("%s is left to the generic body", (_name, call) => {
  expect(decisionAnswer(call)).toBeNull()
})

test("a snippet's decide and rerank calls open to their verdicts and ranking", () => {
  const calls = [hostCall("decide", DECIDE_INPUT, DECIDE_ANSWER), hostCall("rerank", RERANK_INPUT, RERANK_ANSWER)]
  const host = render(<OutputBody output={{ Code: { code: "await decisions.decide()", calls, outcome: { status: "completed" } } }} scope="decisions" />)
  const decide = host.querySelector('.decision-answer[data-helper="decide"]')!
  expect(decide.textContent).toContain("Judged {\"body\":\"crash at startup\"}")
  expect(decide.textContent).toContain("How severe is it?")
  expect(decide.querySelector('.decision-options > li[data-won]')?.textContent).toContain("1 blocking")
  expect(decide.querySelector(".decision-option-description")?.textContent).toBe("no workaround")
  expect(decide.querySelector(".decision-verdict[data-uncertain] .decision-warning")?.textContent).toBe("uncertain, runner-up no 45.0%")
  const rerank = host.querySelector('.decision-answer[data-helper="rerank"]')!
  expect([...rerank.querySelectorAll(".decision-candidate")].map(row => row.textContent)).toEqual(["panic.rs", "boot.rs startup"])
  expect(rerank.querySelectorAll("li[data-relevant]")).toHaveLength(1)
  expect(rerank.textContent).toContain("1 not kept")
})
