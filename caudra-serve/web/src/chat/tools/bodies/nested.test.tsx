import { expect, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"

import type { BatchEntry, CodeCall, ToolOutput } from "@/acp/structured"
import { ParentContext } from "#web/chat/children/source"
import { OutputBody } from "#web/chat/tools/bodies/output"
import { CallDecisionContext } from "#web/chat/tools/decisions"
import { emptySession, reduce } from "@/chat/reducer"
import { fixedTranscript, ServicesContext, TranscriptContext } from "@/chat/transcript"
import type { ChatEvent, ChatSession, Subagent } from "@/chat/types"
import { createAppStore, StoreContext } from "@/store"

const SESSION = "parent"
const BATCH = "batch-call"
const SNIPPET_SHELL_TAIL = "snippet shell output"
const SIBLING_TAIL = "sibling shell output"
const CHILD: Subagent = { id: "trace-the-callers", label: "Trace the callers", state: "working", tokens: null, activity: null, error: null, childSessionId: `${SESSION}/trace-the-callers` }
const HOSTED_SHELL: CodeCall = { server: "caudra", tool: "shell", title: "cargo test", input: {}, status: "running", hosted: { tool: "shell", effect: "mutating" } }
const HOSTED_TASK: CodeCall = { server: "caudra", tool: "task", title: CHILD.label, input: {}, status: "running", hosted: { tool: "task", effect: "orchestrator" } }
const SNIPPET: BatchEntry = {
  tool: "code", effect: "mutating", summary: "Run the tests", status: "Running",
  output: { Code: { code: "await shell('cargo test')", outcome: { status: "running" }, calls: [HOSTED_TASK, HOSTED_SHELL] } },
}
const SIBLING: BatchEntry = { tool: "shell", effect: "mutating", summary: "cargo build", status: "Running" }
const OUTPUT: ToolOutput = { Batch: { entries: [SNIPPET, SIBLING], text: "" } }

const event = (value: object): ChatEvent => ({ type: "structured", notification: { sessionId: SESSION, runId: 1, event: value } as never })
const printed = (toolCallId: string, tail: string) => event({ type: "shellOutput", toolCallId, tail, bytes: tail.length })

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

function rendered(session: ChatSession): HTMLElement {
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
          <TranscriptContext value={fixedTranscript(session)}>
            <CallDecisionContext value={{ id: BATCH }}>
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

  expect(rowOf(host, HOSTED_SHELL.title!).querySelector(".tool-tail")!.textContent).toBe(SNIPPET_SHELL_TAIL)
  expect(rowOf(host, SIBLING.summary).querySelector(".tool-tail")!.textContent).toBe(SIBLING_TAIL)
})

test("a task a batch's snippet runs draws the card of the child it started", () => {
  const host = rendered(running())

  expect(host.querySelector('[data-testid="delegation-card"]')?.textContent).toContain(CHILD.label)
})
