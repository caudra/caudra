import { afterEach, expect, spyOn, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { structuredToolSchema } from "@/acp/structured"
import { decisionChips } from "@/chat/decisions"
import batch from "#web/chat/fixtures/structured/body-batch.json"
import { DecisionChips, DecisionDetails } from "#web/chat/tools/decisions"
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
  expect(document.querySelector('[role="dialog"]')?.textContent).toContain("Screening: flagged")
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

test("a session hiding decisions renders neither the button nor the open-body details", () => {
  const host = render(<ServicesContext value={{ showDecisions: false }}><DecisionChips decisions={[wait]} /><DecisionDetails decisions={[note]} /></ServicesContext>)
  expect(host.childElementCount).toBe(0)
})
