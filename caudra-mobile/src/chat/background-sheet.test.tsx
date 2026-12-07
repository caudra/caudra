import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { router } from "expo-router"

import { HOOK_FEATURE, HOOK_FIRINGS, HOOK_NOTICE, HOOKS_LISTED, listedHooks, NO_HOOK_WATCH, unseenFailures, type HookEntry, type ControlResult } from "@/acp/controls"
import { OPEN_CONVERSATION } from "@/chat/children/words"
import { OPEN_OUTPUT } from "@/chat/shell-view"
import type { Subagent, ToolItem } from "@/chat/types"
import { editTurns } from "@/chat/turns"
import { ARM_LABEL, DISARM_LABEL, HISTORY_LABEL, HOOK_STATES, HOOKS_LABEL, HOOKS_PAUSED_TEXT, PAUSE_ALL_LABEL } from "@/controls/model"
import { LIST_FEATURE, READ_ONLY_TASKS, stopTaskText, TRANSCRIPT_FEATURE, type Task, type TaskList } from "@/orchestration/model"
import { controlsOf, StoreContext, type AppState, type AppStore } from "@/store"
import { BackgroundSheet } from "~/chat/background-sheet"
import type { BackgroundAt } from "~/chat/sheets"
import { openStore, SESSION, sessionWith } from "~/test/chat-session"
import { RUNNING } from "~/test/commission"
import { REMOTE_COMMISSIONS, WATCH } from "@/watch/presentation"
import { watchHref } from "~/navigation/routes"

const AGENT: Task = {
  kind: "agent", owner: { kind: "root" }, task_id: "task-7", invocation_id: "invocation-7", call_id: "call-7", root_call_id: "call-7",
  label: "Fix the flaky test", state: "running", background: false, mode: "build", generation: 1, created_at: 1, updated_at: 2,
  result_truncated: false, reports: ["Found the flaky test."], reports_truncated: false,
}
const SHELL: Task = { ...AGENT, kind: "shell", task_id: "shell-1", invocation_id: "invocation-8", label: "bun run dev", reports: undefined }
const BACKGROUND: Task = { ...AGENT, task_id: "task-9", invocation_id: "invocation-9", label: "Watch the deploy", background: true }
const LIST: TaskList = { tasks: [AGENT, SHELL] }
const STOP_REFUSED = "The task already ended."
const CHILD: Subagent = { id: AGENT.task_id, label: AGENT.label, state: "working", tokens: null, activity: null, error: null }
const ARMED: HookEntry = { name: "nightly", description: "Runs the suite at night", armed: { at: 1 }, status: "idle" }
const IDLE: HookEntry = { ...ARMED, name: "triage", armed: null }
const STOPPED = "needs approval: armed under yolo"

afterEach(() => { jest.clearAllMocks() })
jest.mock("expo-router", () => ({ router: { push: jest.fn() }, useIsFocused: () => true }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))

function storeWith(features: string[], ready = true, list = LIST): AppStore {
  const store = openStore(sessionWith([], { subagents: [CHILD] }), features)
  store.setState({ listTasks: jest.fn<AppState["listTasks"]>(async () => list), ...(ready ? {} : { chatConnection: "connecting" }) })
  return store
}

/** The hook control as the store's own: a listing it answers lands in the store, where the sheet
 * reads it. `answer` names what each request gets back. */
function hookControlOf(store: AppStore, answer: (request: { action: string }) => ControlResult) {
  return jest.fn<AppState["hookControl"]>(async (_, request) => {
    const result = answer(request)
    if (result.kind === HOOKS_LISTED) store.getState().patchControls(SESSION, (controls) => ({ hooks: listedHooks(controls.hooks, result.detail as HookEntry[]) }))
    return result
  })
}

const listing = (...hooks: HookEntry[]): ControlResult => ({ kind: HOOKS_LISTED, detail: hooks })

async function renderSheet(store: AppStore, at?: BackgroundAt) {
  const open = jest.fn()
  await render(
    <StoreContext value={store}>
      <BackgroundSheet sessionId={SESSION} at={at} open={open} onClose={() => undefined} />
    </StoreContext>
  )
  return open
}

test("the sheet opens at the task it names, and showing the hooks counts their failed firings as seen", async () => {
  const store = storeWith([LIST_FEATURE, HOOK_FEATURE])
  store.setState({ hookControl: hookControlOf(store, () => listing(ARMED)) })
  store.getState().patchControls(SESSION, { hooks: { ...NO_HOOK_WATCH, armed: 1, failed: ["fire-1"], seen: 0 } })
  await renderSheet(store, { kind: "task", taskId: SHELL.task_id })
  await screen.findByText(SHELL.label)
  expect(screen.getAllByTestId("task-row").map((row) => row.props.accessibilityState?.selected)).toEqual([false, true])
  expect(unseenFailures(controlsOf(store.getState(), SESSION).hooks)).toBe(0)
})

test("only the parts the session lists show", async () => {
  await renderSheet(storeWith([LIST_FEATURE]))
  expect(await screen.findByText(AGENT.label)).toBeOnTheScreen()
  expect(screen.queryByLabelText(HOOKS_LABEL)).toBeNull()
  expect(screen.queryByText(REMOTE_COMMISSIONS)).toBeNull()
})

test("Tasks lists commissions from the requester and opens Watch only for claimed work", async () => {
  const store = storeWith([LIST_FEATURE])
  const item: ToolItem = {
    type: "tool", key: "tool:commission", id: "commission", early: null,
    call: { title: "commission", toolName: "commission", kind: null, wire: { status: "completed", stage: null }, execution: "succeeded", provenance: "ordinary", content: [], rawInput: null, rawOutput: null, subagentId: null,
      structured: { output: { Peers: { kind: "commission", alias: RUNNING.requester_alias, commission: RUNNING, receipt: null } } } },
  }
  const session = sessionWith()
  const turns = editTurns(session.turns)
  turns.append(item.key)
  const done = { ...RUNNING, id: "com_02", state: "completed", result: "Build fixed", live: undefined } as const
  const readCommissionsOf = jest.fn<AppState["readCommissionsOf"]>(async () => [done.id, RUNNING.id])
  store.setState({ sessions: { [SESSION]: { ...session, turns: turns.done(), entities: { [item.key]: item } } }, commissionViews: { [RUNNING.id]: RUNNING, [done.id]: done }, readCommissionsOf })
  await renderSheet(store)
  expect(readCommissionsOf).toHaveBeenCalledWith(RUNNING.requester_alias)
  expect(screen.getByText(REMOTE_COMMISSIONS)).toBeOnTheScreen()
  expect(await screen.findByText(done.result)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: WATCH }))
  expect(router.push).toHaveBeenCalledWith(watchHref(RUNNING.id))
})

test("a child's task opens its conversation, and a shell opens its output instead", async () => {
  const open = await renderSheet(storeWith([LIST_FEATURE]))
  await screen.findByText(SHELL.label)
  expect(screen.getAllByRole("button", { name: OPEN_CONVERSATION })).toHaveLength(1)
  await fireEvent.press(screen.getByRole("button", { name: OPEN_CONVERSATION }))
  expect(open).toHaveBeenCalledWith({ kind: "child", subagentId: AGENT.task_id, task: AGENT })
  expect(screen.getAllByRole("button", { name: OPEN_OUTPUT })).toHaveLength(1)
  await fireEvent.press(screen.getByRole("button", { name: OPEN_OUTPUT }))
  expect(open).toHaveBeenLastCalledWith({ kind: "shell", shell: { callId: SHELL.call_id, lane: null, taskId: SHELL.task_id } })
})

test("an agent only the task list names opens a conversation on its listed task where the session reads transcripts", async () => {
  const open = await renderSheet(storeWith([LIST_FEATURE, TRANSCRIPT_FEATURE], true, { tasks: [BACKGROUND] }))
  await fireEvent.press(await screen.findByRole("button", { name: OPEN_CONVERSATION }))
  expect(open).toHaveBeenCalledWith({ kind: "child", subagentId: BACKGROUND.task_id, task: BACKGROUND })
})

test("an agent only the task list names has no conversation to open where the session reads no transcripts", async () => {
  await renderSheet(storeWith([LIST_FEATURE], true, { tasks: [BACKGROUND] }))
  await screen.findByText(BACKGROUND.label)
  expect(screen.queryByRole("button", { name: OPEN_CONVERSATION })).toBeNull()
})

test("a child's news does not list the tasks again, a change to the session's tasks does", async () => {
  const store = storeWith([LIST_FEATURE])
  await renderSheet(store)
  await screen.findByText(AGENT.label)
  const session = store.getState().sessions[SESSION]!
  await act(async () => store.setState({ sessions: { [SESSION]: { ...session, subagents: [{ ...CHILD, activity: "Reading" }] } } }))
  expect(store.getState().listTasks).toHaveBeenCalledTimes(1)
  await act(async () => store.setState({ orchestrationRevision: { [SESSION]: 1 } }))
  expect(store.getState().listTasks).toHaveBeenCalledTimes(2)
})

test.each([
  ["an agent", AGENT, "subagent"],
  ["a shell", SHELL, "task"],
] as const)("Stop on %s task stops it and lists the tasks again", async (_, task, kind) => {
  const store = storeWith([LIST_FEATURE])
  const stopChild = jest.fn<AppState["stopChild"]>(async () => {})
  store.setState({ stopChild })
  await renderSheet(store)
  await fireEvent.press(await screen.findByRole("button", { name: stopTaskText(task, false) }))
  expect(stopChild).toHaveBeenCalledWith(SESSION, task.task_id, kind)
  expect(store.getState().listTasks).toHaveBeenCalledTimes(2)
})

test("a refused Stop says why and offers Stop again", async () => {
  const store = storeWith([LIST_FEATURE])
  store.setState({ stopChild: async () => { throw new Error(STOP_REFUSED) } })
  await renderSheet(store)
  await fireEvent.press(await screen.findByRole("button", { name: stopTaskText(AGENT, false) }))
  expect(screen.getByText(STOP_REFUSED)).toBeOnTheScreen()
  expect(screen.getByRole("button", { name: stopTaskText(AGENT, false) })).toBeEnabled()
})

test("a session that is not ready lists its tasks without Stop", async () => {
  await renderSheet(storeWith([LIST_FEATURE], false))
  expect(screen.getByText(READ_ONLY_TASKS)).toBeOnTheScreen()
  expect(await screen.findByRole("button", { name: stopTaskText(AGENT, false) })).toBeDisabled()
})

test("hooks arm, disarm and pause from the sheet", async () => {
  const store = storeWith([HOOK_FEATURE])
  const hookControl = hookControlOf(store, () => listing(ARMED, IDLE))
  store.setState({ hookControl })
  await renderSheet(store)
  await fireEvent.press(await screen.findByRole("button", { name: ARM_LABEL }))
  expect(hookControl).toHaveBeenCalledWith(SESSION, { action: "arm", name: IDLE.name })
  await fireEvent.press(screen.getByRole("button", { name: DISARM_LABEL }))
  expect(hookControl).toHaveBeenCalledWith(SESSION, { action: "disarm", name: ARMED.name })
  await fireEvent.press(screen.getByRole("button", { name: PAUSE_ALL_LABEL }))
  expect(hookControl).toHaveBeenCalledWith(SESSION, { action: "pause" })
  expect(screen.getByText(HOOKS_PAUSED_TEXT)).toBeOnTheScreen()
})

test("a hook stopped for approval shows that state and why", async () => {
  const store = storeWith([HOOK_FEATURE])
  const stopped: HookEntry = { ...IDLE, availability: { kind: "needs_approval", reason: STOPPED } }
  store.setState({ hookControl: hookControlOf(store, () => listing(stopped)) })
  await renderSheet(store)
  expect(await screen.findByText(HOOK_STATES.needsApproval.label)).toBeOnTheScreen()
  expect(screen.getByText(STOPPED)).toBeOnTheScreen()
})

test("an open sheet shows a hook the runtime stopped once its notice arrives", async () => {
  const store = storeWith([HOOK_FEATURE])
  let stopped = false
  store.setState({ hookControl: hookControlOf(store, () => listing(stopped ? { ...IDLE, availability: { kind: "needs_approval", reason: STOPPED } } : ARMED)) })
  await renderSheet(store)
  expect(await screen.findByText(HOOK_STATES.armed.label)).toBeOnTheScreen()

  stopped = true
  await act(async () => store.getState().receiveRuntime(SESSION, { type: HOOK_NOTICE, hook: ARMED.name, text: STOPPED }))

  expect(await screen.findByText(HOOK_STATES.needsApproval.label)).toBeOnTheScreen()
  expect(screen.getByText(STOPPED)).toBeOnTheScreen()
})

test("History lists a hook's newest firings with their event and outcome", async () => {
  const store = storeWith([HOOK_FEATURE])
  const firing = { fire_id: "fire-1", trigger: "goal_finished", status: "completed", reason: null, queued_at: 0, finished_at: 60_000 }
  const hookControl = hookControlOf(store, (request) => (request.action === "history" ? { kind: HOOK_FIRINGS, detail: [firing] } : listing(ARMED)))
  store.setState({ hookControl })
  await renderSheet(store)

  await fireEvent.press(await screen.findByRole("button", { name: HISTORY_LABEL }))

  expect(hookControl).toHaveBeenCalledWith(SESSION, { action: "history", name: ARMED.name })
  expect(await screen.findByText(/goal finished · completed$/)).toBeOnTheScreen()
})
