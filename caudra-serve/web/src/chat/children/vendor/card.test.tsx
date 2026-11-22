import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { emptySession, reduce } from "@/chat/reducer"
import { openTranscriptText } from "#web/chat/subagent-card"
import { deriveRows } from "@/chat/timeline"
import { TimelineItem } from "#web/chat/timeline-row"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import type { Ask, ChatEvent, ChatSession, Subagent } from "@/chat/types"
import { createAppStore, StoreContext } from "@/store"

import { SHOWN_STEPS } from "../delegation-card"
import { ParentContext } from "../source"
import { CHILD_DETAILS, earlierSteps } from "@/chat/children/words"
import { VendorCard } from "./card"
import { projectedId } from "@/chat/children/vendor/ids"

const PARENT = "parent"
const CHILD = "find-the-callers"
const LABEL = "Find the callers"
const GRANDCHILD = "trace-the-callers"
const GRANDCHILD_LABEL = "Trace the callers"
const NESTED_CALL = "delegate-on"
const CALLS = SHOWN_STEPS + 2
const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const subagent = (id: string, label: string): Subagent => ({ id, label, state: "working", tokens: null, activity: null, error: null })

/** A call of the child `subagentId`, as the server projects it on the parent: under `<subagentId>:<callId>`, titled with the child's label. */
function projected(subagentId: string, label: string, callId: string, title: string, toolName = "file_read"): ChatEvent {
  const update = { sessionUpdate: "tool_call", toolCallId: projectedId(subagentId, callId), title: `${label}: ${title}`, status: "completed", _meta: { caudra: { toolName, subagentId } } }
  return { type: "update", update: update as SessionUpdate }
}

const projectedRead = (n: number) => projected(CHILD, LABEL, `read-${n}`, `file-${n}.ts`)

function tree(parent: ChatSession, shown: ReactNode): ReactNode {
  const store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
  })
  return (
    <StoreContext value={store}>
      <ParentContext value={{ sessionId: PARENT, subscribe: () => () => undefined, get: () => parent }}>
        <TranscriptContext value={fixedTranscript(parent)}>{shown}</TranscriptContext>
      </ParentContext>
    </StoreContext>
  )
}

function rendered(parent: ChatSession, shown: ReactNode): HTMLElement {
  const host = document.createElement("div")
  host.innerHTML = renderToStaticMarkup(tree(parent, shown))
  return host
}

/** The card of the child, shown live with its Details open. */
function card(parent: ChatSession): HTMLElement {
  const host = document.createElement("div")
  document.body.append(host)
  const root = createRoot(host)
  roots.push(root)
  act(() => root.render(tree(parent, <VendorCard subagent={subagent(CHILD, LABEL)} />)))
  const fold = host.querySelector<HTMLDetailsElement>('[data-testid="subagent"] > .delegation-body > details')!
  expect(fold.querySelector("summary")!.textContent).toBe(CHILD_DETAILS)
  act(() => {
    fold.open = true
    fold.dispatchEvent(new Event("toggle"))
  })
  return host.querySelector<HTMLElement>('[data-testid="subagent"]')!
}

const targets = (steps: Element) => [...steps.querySelectorAll(":scope > li > .tool-header .tool-target")].map((target) => target.textContent)

test("a Vendor child's card folds its latest calls by what they worked on, counts the earlier ones, and opens the whole transcript", () => {
  const shown = card(reduce(emptySession(PARENT, null), Array.from({ length: CALLS }, (_, index) => projectedRead(index + 1))))
  const steps = [...shown.querySelectorAll<HTMLElement>('[data-testid="delegation-step"]')]

  expect(steps.map((step) => step.querySelector(".tool-target")!.textContent)).toEqual(Array.from({ length: SHOWN_STEPS }, (_, index) => `file-${CALLS - SHOWN_STEPS + index + 1}.ts`))
  expect(shown.querySelector(".delegation-earlier")!.textContent).toBe(earlierSteps(CALLS - SHOWN_STEPS))
  expect([...shown.querySelectorAll("summary")].map((summary) => summary.textContent)).toContain(openTranscriptText(CALLS))
})

test("a running Vendor child's card names its latest call as its own conversation titles it", () => {
  const activity = card(reduce(emptySession(PARENT, null), [projectedRead(1), projectedRead(2)])).querySelector('[data-testid="delegation-activity"]')!.textContent

  expect(activity).toEndWith("file-2.ts")
  expect(activity).not.toContain(LABEL)
})

test("a Vendor child's card folds the calls of a child it started under the call that started it", () => {
  const reduced = reduce(emptySession(PARENT, null), [
    projectedRead(1),
    projected(CHILD, LABEL, NESTED_CALL, GRANDCHILD_LABEL, "task"),
    projected(GRANDCHILD, GRANDCHILD_LABEL, "read-1", "nested.ts"),
  ])
  const parent = { ...reduced, subagents: [subagent(CHILD, LABEL), subagent(GRANDCHILD, GRANDCHILD_LABEL)], delegations: { [projectedId(CHILD, NESTED_CALL)]: GRANDCHILD } }
  const shown = card(parent)

  expect(targets(shown.querySelector('[data-depth="0"]')!)).toEqual(["file-1.ts", GRANDCHILD_LABEL])
  expect(targets(shown.querySelector('[data-depth="1"]')!)).toEqual(["nested.ts"])
})

test.each([
  ["a Vendor child's call, which takes no row, keeps its ask on the timeline", projectedId(CHILD, "write"), 1],
  ["the parent's own call, whose card asks, leaves the timeline no ask", "write", 0],
])("waiting for approval, %s", (_name, toolCallId, asks) => {
  const ask: Ask = { kind: "permission", requestId: 1, toolCall: { toolCallId, title: "Write" }, options: [], replaced: false }
  const waiting = { sessionUpdate: "tool_call", toolCallId, title: "Write", status: "pending", _meta: { caudra: { toolName: "file_write", stage: "awaitingApproval", ...(toolCallId === "write" ? {} : { subagentId: CHILD }) } } }
  const parent = reduce(emptySession(PARENT, null), [{ type: "update", update: waiting as SessionUpdate }, { type: "ask", ask }])
  const shown = rendered(parent, deriveRows(null, parent).rows.map((row) => <TimelineItem key={row.key} row={row} />))

  expect(shown.querySelectorAll('[data-testid="inline-ask"]')).toHaveLength(asks)
})

const BATCH_CALL = "batch-call"
const SIBLING = "map-the-callees"
const SIBLING_LABEL = "Map the callees"

test("children a batch started draw their cards inside the batch, each as its tier draws it", () => {
  const delegation = (summary: string) => ({ tool: "task", effect: "orchestrator", summary, status: "Running" })
  const batch = { sessionUpdate: "tool_call", toolCallId: BATCH_CALL, title: "Batching 2 tools", status: "in_progress", _meta: { caudra: { toolName: "batch", output: { Batch: { entries: [delegation(LABEL), delegation(SIBLING_LABEL)], text: "" } } } } }
  const reduced = reduce(emptySession(PARENT, null), [{ type: "update", update: batch as SessionUpdate }, projectedRead(1)])
  const withSession: Subagent = { ...subagent(SIBLING, SIBLING_LABEL), childSessionId: `${PARENT}/${SIBLING}` }
  const parent = { ...reduced, subagents: [subagent(CHILD, LABEL), withSession], delegations: { [`${BATCH_CALL}:0`]: CHILD, [`${BATCH_CALL}:1`]: SIBLING } }
  const rows = deriveRows(null, parent).rows
  const shown = rendered(parent, rows.map((row) => <TimelineItem key={row.key} row={row} />))
  const inBatch = shown.querySelector('[data-testid="tool-card"][data-tool="batch"]')!

  expect(rows).toHaveLength(1)
  expect(inBatch.querySelector('[data-testid="subagent"]')!.getAttribute("data-child")).toBe(CHILD)
  expect(inBatch.querySelectorAll('[data-testid="delegation-card"]')).toHaveLength(1)
})

const QUESTION_CALL = "ask-region"
const REGION_ANSWERS = { Answers: [{ header: "Region", labels: ["eu"] }] }
const PUT_OFF = { Plain: { text: "The question waits as a task." } }
const SECRET = { kind: "secret", name: "TOKEN" } as const

test.each<[string, Partial<Extract<Ask, { kind: "question" }>>, string, "completed" | "in_progress", unknown, number]>([
  ["the agent's question, whose call shows the answers, leaves the timeline no row", {}, "question", "completed", REGION_ANSWERS, 0],
  ["the agent's question, while its call still settles, leaves the timeline no row", {}, "question", "in_progress", undefined, 0],
  ["a question put off keeps its row, as its call shows no answers", {}, "question", "completed", PUT_OFF, 1],
  ["a secret keeps its row", { questions: [{ question: "Token?", header: "Token", options: [], multiple: false, optional: false, default: [], answer: SECRET }] }, "request_secret", "in_progress", undefined, 1],
  ["a question no call on the page asked keeps its row", { callId: "elsewhere" }, "question", "completed", REGION_ANSWERS, 1],
])("once answered, %s", (_name, change, toolName, status, output, asks) => {
  const ask: Ask = { kind: "question", requestId: 1, nativeId: "q", message: "", questions: [], source: null, subagentId: null, callId: QUESTION_CALL, ...change }
  const call = { sessionUpdate: "tool_call", toolCallId: QUESTION_CALL, title: "Ask", status, _meta: { caudra: { toolName, ...(output === undefined ? {} : { output }) } } }
  const parent = reduce(emptySession(PARENT, null), [{ type: "update", update: call as SessionUpdate }, { type: "ask", ask }, { type: "ask-settled", requestId: 1, answer: "eu" }])
  const shown = rendered(parent, deriveRows(null, parent).rows.map((row) => <TimelineItem key={row.key} row={row} />))

  expect(shown.querySelectorAll('[data-testid="inline-ask"]')).toHaveLength(asks)
})
