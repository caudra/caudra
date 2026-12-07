import { expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen, within } from "@testing-library/react-native"
import type { ReactElement } from "react"

import { NO_HOOK_WATCH } from "@/acp/controls"
import { NEEDS_ANSWER } from "@/chat/children/words"
import { ownerText, SHELL_COMMAND } from "@/chat/shell-view"
import type { Ask, Subagent } from "@/chat/types"
import { HOOKS_LABEL, needsApprovalText } from "@/controls/model"
import type { SessionStatus } from "@/events/stream"
import { BACKGROUND, FOREGROUND_TIP, LIST_FEATURE, type Task, type TaskList } from "@/orchestration/model"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { ActivityChip, ActivitySheet, armedText, failedText, moreText, RUNNING_AGENTS, runningText, SHELLS, WAITING_FOR_YOU, waitingText } from "~/chat/activity-sheet"
import type { ChatSheet } from "~/chat/sheets"
import { openStore, SESSION, sessionWith } from "~/test/chat-session"

const WORKER: Subagent = { id: "child-1", label: "Fix the parser", state: "working", tokens: null, activity: "Reading the lexer", error: null, startedAt: 1000 }
const ASKER: Subagent = { ...WORKER, id: "child-2", label: "Check the flake", activity: null }
const ASK: Ask = { kind: "question", requestId: 1, nativeId: "question-1", message: "Which test?", questions: [], source: null, subagentId: ASKER.id }
const AGENT_TASK: Task = {
  kind: "agent", owner: null, task_id: WORKER.id, invocation_id: "invocation-1", call_id: "call-1", root_call_id: "call-1", label: WORKER.label, state: "running",
  background: true, mode: "build", generation: 1, created_at: 1, updated_at: 2, result_truncated: false, reports_truncated: false,
}
const SHELL_TASK: Task = { ...AGENT_TASK, kind: "shell", task_id: "shell-1", invocation_id: "invocation-2", call_id: "call-2", label: "bun run dev" }
const LIST: TaskList = { tasks: [AGENT_TASK, SHELL_TASK] }
const FOREGROUND_CALL = "call-3"
const TOLD: SessionStatus = {
  session: SESSION, state: null, subagents: [{ id: WORKER.id, name: WORKER.label, started_at_ms: 1000 }], more: 2, holder: null, shells: 2,
  running_shells: [{ call_id: FOREGROUND_CALL, subagent: WORKER.id, started_at_ms: 1000 }],
}
const AGENT_ROWS = [WORKER, ASKER].length

jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))

function busyStore(): AppStore {
  const store = openStore(sessionWith([], { subagents: [WORKER, ASKER], asks: [ASK] }), [LIST_FEATURE])
  store.setState({ listTasks: jest.fn<AppState["listTasks"]>(async () => LIST), statuses: { [SESSION]: TOLD } })
  store.getState().patchControls(SESSION, { hooks: { ...NO_HOOK_WATCH, armed: 2, failed: ["fire-1"], seen: 0 } })
  return store
}

async function renderWith(store: AppStore, element: (open: (sheet: ChatSheet) => void) => ReactElement) {
  const open = jest.fn<(sheet: ChatSheet) => void>()
  await render(<StoreContext value={store}>{element(open)}</StoreContext>)
  return open
}

test("the chip stays hidden while nothing runs or waits", async () => {
  await renderWith(openStore(sessionWith(), [LIST_FEATURE]), (open) => <ActivityChip sessionId={SESSION} open={open} />)
  expect(screen.queryByTestId("activity-chip")).toBeNull()
})

test("the chip counts what runs, badges what waits and failed, and opens the activity sheet", async () => {
  const open = await renderWith(busyStore(), (open) => <ActivityChip sessionId={SESSION} open={open} />)
  const running = TOLD.subagents.length + TOLD.more + TOLD.shells!
  const chip = await screen.findByRole("button", { name: [runningText(running), waitingText(1), failedText(1)].join(", ") })
  expect(within(chip).getByTestId("activity-waiting")).toHaveTextContent(waitingText(1))
  expect(within(chip).getByTestId("activity-failed")).toHaveTextContent(failedText(1))
  await fireEvent.press(chip)
  expect(open).toHaveBeenCalledWith({ kind: "activity" })
})

test("the sheet lists each group with how each runs and opens each row where it lives", async () => {
  const open = await renderWith(busyStore(), (open) => <ActivitySheet sessionId={SESSION} open={open} onClose={jest.fn()} />)
  const agents = within(await screen.findByLabelText(RUNNING_AGENTS))
  expect(agents.getByText(moreText(TOLD.subagents.length + TOLD.more - AGENT_ROWS))).toBeOnTheScreen()
  expect(agents.getByText(WORKER.activity!)).toBeOnTheScreen()
  await fireEvent.press(agents.getByRole("button", { name: new RegExp(WORKER.label) }))
  const worker: ChatSheet = { kind: "child", subagentId: WORKER.id, task: AGENT_TASK }
  expect(open.mock.lastCall).toEqual([worker])

  expect(agents.getByLabelText(BACKGROUND)).toBeOnTheScreen()

  const shells = within(screen.getByLabelText(SHELLS))
  const foreground = within(shells.getByRole("button", { name: new RegExp(SHELL_COMMAND) }))
  expect(foreground.getByLabelText(FOREGROUND_TIP)).toBeOnTheScreen()
  expect(foreground.getByText(ownerText(WORKER.label))).toBeOnTheScreen()
  expect(foreground.getByTestId("activity-shell-clock")).toBeOnTheScreen()
  await fireEvent.press(shells.getByRole("button", { name: new RegExp(SHELL_COMMAND) }))
  expect(open).toHaveBeenLastCalledWith({ kind: "shell", shell: { callId: FOREGROUND_CALL, lane: WORKER.id } })
  const background = shells.getByRole("button", { name: new RegExp(SHELL_TASK.label) })
  expect(within(background).getByLabelText(BACKGROUND)).toBeOnTheScreen()
  await fireEvent.press(background)
  expect(open).toHaveBeenLastCalledWith({ kind: "shell", shell: { callId: SHELL_TASK.call_id, lane: null, taskId: SHELL_TASK.task_id } })

  const waiting = within(screen.getByLabelText(WAITING_FOR_YOU))
  expect(waiting.getByText(NEEDS_ANSWER)).toBeOnTheScreen()
  await fireEvent.press(waiting.getByRole("button", { name: new RegExp(ASKER.label) }))
  expect(open).toHaveBeenLastCalledWith({ kind: "child", subagentId: ASKER.id })

  const hooks = within(screen.getByTestId("activity-hooks"))
  expect(hooks.getByText(armedText(2))).toBeOnTheScreen()
  expect(hooks.getByText(failedText(1))).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: new RegExp(HOOKS_LABEL) }))
  expect(open).toHaveBeenLastCalledWith({ kind: "background", at: { kind: "hooks" } })
})

test("a hook that needs approval shows the chip and its hooks row with nothing running", async () => {
  const store = openStore(sessionWith(), [LIST_FEATURE])
  store.getState().patchControls(SESSION, { hooks: { ...NO_HOOK_WATCH, needsApproval: 1 } })
  await renderWith(store, (open) => (
    <>
      <ActivityChip sessionId={SESSION} open={open} />
      <ActivitySheet sessionId={SESSION} open={open} onClose={jest.fn()} />
    </>
  ))
  expect(within(screen.getByTestId("activity-chip")).getByTestId("activity-hooks-stopped")).toHaveTextContent(needsApprovalText(1))
  expect(within(screen.getByTestId("activity-hooks")).getByTestId("activity-hooks-approval")).toHaveTextContent(needsApprovalText(1))
})
