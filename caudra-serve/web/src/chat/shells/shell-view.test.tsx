import { RequestError } from "@agentclientprotocol/sdk"
import type { ToolCallStatus } from "@agentclientprotocol/sdk"
import { afterEach, describe, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { SHELL_CONTROL_FEATURE, type ShellCall } from "@/acp/shell"
import { TASK_OUTPUT_FEATURE, type TaskOutputTarget, type TaskReport } from "@/acp/tasks"
import { toolKey } from "@/chat/draft"
import { emptySession } from "@/chat/reducer"
import { LIVE_OUTPUT_UNAVAILABLE, SHELL_CONFLICTS } from "@/chat/shell-view"
import type { ChatSession, ToolItem } from "@/chat/types"
import { createAppStore, NO_CONTROLS, openShellOf, StoreContext, useApp, type AppStore, type ShellTarget } from "@/store"
import { runAt } from "@/test/transcript"

import { ParentContext } from "#web/chat/children/source"

import { ShellView } from "./shell-view"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PARENT = "parent"
const CALL = "call-1"
const TASK = "shell-9"
const TAIL = "building…\n"
const INVALID_REQUEST = -32600

const mounted: Root[] = []
afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function shellItem(status: ToolCallStatus): ToolItem {
  const call = { title: "make", toolName: "shell", kind: "execute" as const, ...runAt(status), content: [], rawInput: { command: "make" }, rawOutput: null, subagentId: null, tail: TAIL }
  return { type: "tool", key: toolKey(CALL), id: CALL, early: null, call }
}

function Opened() {
  const shell = useApp((state) => openShellOf(state, PARENT))
  return shell && <ShellView sessionId={PARENT} shell={shell} mode="split" ready />
}

interface Calls {
  moved: ShellCall[]
  stopped: ShellCall[]
  killed: string[][]
  read: TaskOutputTarget[]
}

/** The view of `shell` on a ready session holding `fields`, offering `features`, whose server answers a move with `moved`. */
function view(fields: Partial<ChatSession>, features: string[], shell: ShellTarget, moved: () => Promise<string> = () => Promise.resolve(TASK)) {
  const store: AppStore = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
  })
  const calls: Calls = { moved: [], stopped: [], killed: [], read: [] }
  store.setState({
    chatConnection: "open",
    sessions: { [PARENT]: { ...emptySession(PARENT, null), readiness: "ready", ...fields } },
    sessionControls: { [PARENT]: { ...NO_CONTROLS, features } },
    backgroundShell: (_sessionId: string, call: ShellCall) => {
      calls.moved.push(call)
      return moved()
    },
    stopShell: async (_sessionId: string, call: ShellCall) => void calls.stopped.push(call),
    stopChild: async (...args: string[]) => void calls.killed.push(args),
    taskOutput: (_sessionId: string, target: TaskOutputTarget) => {
      calls.read.push(target)
      return new Promise(() => undefined)
    },
  } as never)
  store.getState().openShell(PARENT, shell)
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <StoreContext value={store}>
        <ParentContext value={{ sessionId: PARENT, subscribe: store.subscribe, get: () => store.getState().sessions[PARENT] }}>
          <Opened />
        </ParentContext>
      </StoreContext>,
    ),
  )
  const byTestId = (testId: string) => document.querySelector<HTMLElement>(`[data-testid="${testId}"]`)
  const open = () => act(async () => void byTestId("shell-view-menu")!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  const items = () => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].map((item) => item.dataset.testid ?? item.textContent)
  const alert = () => container.querySelector('[role="alert"]')?.textContent ?? null
  return { store, calls, byTestId, open, items, alert }
}

function backgroundTask(state: string, output?: string): Partial<ChatSession> {
  const task: TaskReport = { sessionId: PARENT, taskId: TASK, toolCallId: CALL, command: "make", state, ...(output !== undefined && { output }) }
  return { entities: { [`task:${TASK}`]: { type: "task", key: `task:${TASK}`, task } } }
}

describe("a command running in its turn", () => {
  const running = () => ({ entities: { [toolKey(CALL)]: shellItem("in_progress") } })

  test("shows what it prints in a window that follows it", () => {
    const { byTestId } = view(running(), [], { callId: CALL, lane: null })

    expect([byTestId("shell-view")?.dataset.running, byTestId("tool-window")?.textContent?.includes(TAIL)]).toEqual(["true", true])
  })

  test("moves to the background where the server offers it, and the view follows its task", async () => {
    const { store, calls, byTestId, open } = view(running(), [SHELL_CONTROL_FEATURE], { callId: CALL, lane: null })

    await open()
    await act(async () => byTestId("shell-to-background")!.click())

    expect(calls.moved).toEqual([{ toolCallId: CALL }])
    expect(openShellOf(store.getState(), PARENT)).toEqual({ kind: "shell", callId: CALL, lane: null, taskId: TASK } as never)
    expect(byTestId("shell-view")?.dataset.task).toBe(TASK)
  })

  test("a move the server refuses says why in plain words", async () => {
    const refused = () => Promise.reject(new RequestError(INVALID_REQUEST, "refused", { details: "no slot", kind: "stayed" }))
    const { byTestId, open, alert } = view(running(), [SHELL_CONTROL_FEATURE], { callId: CALL, lane: null }, refused)

    await open()
    await act(async () => byTestId("shell-to-background")!.click())

    expect(alert()).toBe(SHELL_CONFLICTS.stayed)
  })

  test("stops once the reader confirms, by its call", async () => {
    const { calls, byTestId, open } = view(running(), [SHELL_CONTROL_FEATURE], { callId: CALL, lane: null })

    await open()
    act(() => byTestId("stop-shell")!.click())
    await act(async () => byTestId("confirm-stop-shell")!.click())

    expect([calls.stopped, calls.killed]).toEqual([[{ toolCallId: CALL }], []])
  })

  test("offers neither where the server cannot stop or move it", async () => {
    const { items, open } = view(running(), [], { callId: CALL, lane: null })

    await open()

    expect(items().filter((item) => item === "shell-to-background" || item === "stop-shell")).toEqual([])
  })
})

describe("a command running in the background", () => {
  test("reads what it printed so far as the view opens, and shows it live", () => {
    const fields = { ...backgroundTask("running"), taskOutputs: { [TASK]: { invocationId: "inv", toolCallId: CALL, tail: TAIL, bytes: TAIL.length } } }

    const { calls, byTestId } = view(fields, [TASK_OUTPUT_FEATURE], { callId: CALL, lane: null, taskId: TASK })

    expect(calls.read).toEqual([{ taskId: TASK }])
    expect(byTestId("tool-window")?.textContent?.includes(TAIL)).toBe(true)
  })

  test("says its output shows once it ends where the server sends none live, then shows its report", () => {
    const { store, byTestId } = view(backgroundTask("running"), [], { callId: CALL, lane: null, taskId: TASK })
    expect(byTestId("shell-note")?.textContent).toContain(LIVE_OUTPUT_UNAVAILABLE)

    act(() => store.setState({ sessions: { [PARENT]: { ...store.getState().sessions[PARENT], ...backgroundTask("completed", "all done") } } } as never))

    expect([byTestId("shell-note"), byTestId("tool-window")?.textContent]).toEqual([null, "all done"])
  })

  test("stops through its task once the reader confirms", async () => {
    const { calls, byTestId, open } = view(backgroundTask("running"), [SHELL_CONTROL_FEATURE], { callId: CALL, lane: null, taskId: TASK })

    await open()
    act(() => byTestId("stop-shell")!.click())
    await act(async () => byTestId("confirm-stop-shell")!.click())

    expect([calls.killed, calls.stopped]).toEqual([[[PARENT, TASK, "task"]], []])
  })
})
