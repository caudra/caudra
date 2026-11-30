import { expect, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"

import type { BatchEntry, CodeCall, ToolOutput } from "@/acp/structured"
import { EMPTY_THREAD } from "@/btw/reducer"
import { btwTranscript } from "@/btw/transcript"
import { ParentContext } from "#web/chat/children/source"
import { OutputBody } from "#web/chat/tools/bodies/output"
import { CallDecisionContext } from "#web/chat/tools/decisions"
import { toolKey } from "@/chat/draft"
import { emptySession, reduce } from "@/chat/reducer"
import { fixedTranscript, ServicesContext, TranscriptContext } from "@/chat/transcript"
import type { ChatEvent, ChatSession, Decision, Subagent, Transcript } from "@/chat/types"
import { createAppStore, StoreContext } from "@/store"

const SESSION = "parent"
const BATCH = "batch-call"
const SNIPPET_SHELL_TAIL = "snippet shell output"
const SIBLING_TAIL = "sibling shell output"
const SIBLING_PRINTED_LINES = 300
const NESTED_CHIP = "may write"
const CHILD: Subagent = { id: "trace-the-callers", label: "Trace the callers", state: "working", tokens: null, activity: null, error: null, childSessionId: `${SESSION}/trace-the-callers` }
const HOSTED_SHELL: CodeCall = { server: "caudra", tool: "shell", title: "cargo test", input: {}, status: "running", hosted: { tool: "shell", effect: "mutating" } }
const HOSTED_TASK: CodeCall = { server: "caudra", tool: "task", title: CHILD.label, input: {}, status: "running", hosted: { tool: "task", effect: "orchestrator" } }
const ASIDE = "aside-1"
const SNIPPET: BatchEntry = {
  tool: "code", effect: "mutating", summary: "Run the tests", status: "Running",
  output: { Code: { code: "await shell('cargo test')", outcome: { status: "running" }, calls: [HOSTED_TASK, HOSTED_SHELL] } },
}
const SIBLING: BatchEntry = { tool: "shell", effect: "mutating", summary: "cargo build", status: "Running" }
const OUTPUT: ToolOutput = { Batch: { entries: [SNIPPET, SIBLING], text: "" } }

const event = (value: object): ChatEvent => ({ type: "structured", notification: { sessionId: SESSION, runId: 1, event: value } as never })
const printed = (toolCallId: string, tail: string, count?: number) => event({ type: "shellOutput", toolCallId, tail, bytes: tail.length, lines: count })

function running(): ChatSession {
  const started: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call", toolCallId: BATCH, title: "Batching 2 tools", status: "in_progress", _meta: { caudra: { toolName: "batch" } } } }
  const reduced = reduce(emptySession(SESSION, null), [
    started,
    event({ type: "batch_progress", id: BATCH, index: 0, entry: SNIPPET }),
    event({ type: "batch_progress", id: BATCH, index: 1, entry: SIBLING }),
    printed(`${BATCH}:0:1`, SNIPPET_SHELL_TAIL),
    printed(`${BATCH}:1`, SIBLING_TAIL),
  ])
  return { ...reduced, subagents: [CHILD], delegations: { [`${BATCH}:0:0`]: CHILD.id } }
}

function rendered(session: ChatSession, decisions?: readonly Decision[], transcript: Transcript = session, key = toolKey(BATCH)): HTMLElement {
  const store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
  })
  const host = document.createElement("div")
  host.innerHTML = renderToStaticMarkup(
    <StoreContext value={store}>
      <ParentContext value={{ sessionId: SESSION, subscribe: () => () => undefined, get: () => session }}>
        <ServicesContext value={{ sessionId: SESSION }}>
          <TranscriptContext value={fixedTranscript(transcript)}>
            <CallDecisionContext value={{ key, id: BATCH, decisions }}>
              <OutputBody output={OUTPUT} scope="nested-runner" />
            </CallDecisionContext>
          </TranscriptContext>
        </ServicesContext>
      </ParentContext>
    </StoreContext>
  )
  return host
}

const rowOf = (host: HTMLElement, target: string) =>
  [...host.querySelectorAll<HTMLElement>('[data-testid="nested-call"]')].find((row) => row.querySelector(".tool-target")?.textContent === target)!

test("a shell a batch's snippet runs shows what it printed, never what the batch's own call of the same index did", () => {
  const host = rendered(running())

  expect(rowOf(host, HOSTED_SHELL.title!).querySelector(".output-box-text")!.textContent).toBe(SNIPPET_SHELL_TAIL)
  expect(rowOf(host, SIBLING.summary).querySelector(".output-box-text")!.textContent).toBe(SIBLING_TAIL)
})

test("a shell a batch runs counts every line it printed before those its box shows, where the server says how many", () => {
  const host = rendered(reduce(running(), [printed(`${BATCH}:1`, SIBLING_TAIL, SIBLING_PRINTED_LINES)]))

  expect(rowOf(host, SIBLING.summary).querySelector(".output-box-above")!.textContent).toBe(`↑ ${SIBLING_PRINTED_LINES - 1} earlier lines`)
  expect(rowOf(host, HOSTED_SHELL.title!).querySelector(".output-box-above")).toBeNull()
})

test("a batch in a side answer shows what its calls print, under keys the side thread leads with its exchange's", () => {
  const answer = running()
  const thread = btwTranscript({ ...EMPTY_THREAD, exchanges: [{ key: ASIDE, question: "What ran?", asideId: ASIDE, answer, outcome: "pending" }] })
  const key = Object.keys(thread.entities).find((entity) => entity.endsWith(toolKey(BATCH)))!
  const host = rendered(answer, undefined, thread, key)

  expect(key).not.toBe(toolKey(BATCH))
  expect(rowOf(host, HOSTED_SHELL.title!).querySelector(".output-box-text")!.textContent).toBe(SNIPPET_SHELL_TAIL)
  expect(rowOf(host, SIBLING.summary).querySelector(".output-box-text")!.textContent).toBe(SIBLING_TAIL)
})

test("a decision about a shell a batch's snippet ran shows on that shell alone", () => {
  const decision: Decision = { subject: `${BATCH}:0:1`, feature: "shell", label: "shell_effect", chip: NESTED_CHIP, state: "settled", tone: "loud", mode: "enforce", outcome: "acted", summary: "Shell can write", details: [] }
  const host = rendered(running(), [decision])

  expect(rowOf(host, HOSTED_SHELL.title!).querySelector(".decision-chips")?.textContent).toContain(NESTED_CHIP)
  for (const other of [SNIPPET.summary, SIBLING.summary]) expect(rowOf(host, other).querySelector(".tool-header")!.querySelector(".decision-chips")).toBeNull()
  expect(host.querySelectorAll(".decision-chips")).toHaveLength(1)
})

test("a task a batch's snippet runs draws the card of the child it started", () => {
  const host = rendered(running())

  expect(host.querySelector('[data-testid="delegation-card"]')?.textContent).toContain(CHILD.label)
})
