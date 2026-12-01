import type { ToolCallStatus } from "@agentclientprotocol/sdk"
import { RequestError } from "@agentclientprotocol/sdk"
import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react-native"
import { setStringAsync } from "expo-clipboard"
import { Alert } from "react-native"

import { SHELL_CONTROL_FEATURE } from "@/acp/shell"
import type { ToolOutput } from "@/acp/structured"
import { TASK_OUTPUT_FEATURE, type TaskReport } from "@/acp/tasks"
import { STOP_KEEPS } from "@/chat/children/words"
import { toolKey } from "@/chat/draft"
import { SHOW_IN_CHAT, type CallSite } from "@/chat/reveal"
import { LIVE_OUTPUT_UNAVAILABLE, SHELL_COMMAND_ACTIONS, SHELL_CONFLICTS, STOP_COMMAND, STOP_FOREGROUND_KEEPS } from "@/chat/shell-view"
import type { ChatSession, Subagent, ToolItem } from "@/chat/types"
import { BACKGROUND, FOREGROUND_TIP } from "@/orchestration/model"
import { StoreContext, type AppState, type AppStore, type ShellTarget } from "@/store"
import { runAt } from "@/test/transcript"
import { ShellSheet } from "~/chat/shell-sheet"
import { OpenSheet, ShowCallInChat, type ChatSheet } from "~/chat/sheets"
import { openStore, SESSION, sessionWith } from "~/test/chat-session"

const CALL = "call-1"
const TASK = "shell-9"
const TAIL = "building…"
const REPORT = "all done"
const COMMAND = "make"
const INVALID_REQUEST = -32600
const FILTERED = "1 passed"
const RAW_LINE = "test a ok"
const RAW_OUT = `${RAW_LINE}\n${FILTERED}\n`
const SHELL_RESULT: Extract<ToolOutput, { Shell: unknown }>["Shell"] = {
  model_text: FILTERED, relative_workdir: ".", timeout_ms: 1000, duration_ms: 10, exit_code: 0, signal: null, timed_out: false, output_limit_exceeded: false,
  final_sequence: 1, stdout_utf8_bytes: RAW_OUT.length, stderr_utf8_bytes: 0, stdout: RAW_OUT, stderr: "",
  stdout_capture_truncated: false, stderr_capture_truncated: false, stdout_preview_truncated: false, stderr_preview_truncated: false,
  stdout_redraws_collapsed: 0, stderr_redraws_collapsed: 0, filter: { stages: ["dedupe"], unfiltered_utf8_bytes: 100, filtered_utf8_bytes: 10 },
}
const ROOT_SHELL: ShellTarget = { callId: CALL, lane: null }
const CHILD: Subagent = { id: "child-1", label: "Fix the parser", state: "working", tokens: null, activity: null, error: null }

jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
afterEach(() => { jest.restoreAllMocks() })

function shellItem(status: ToolCallStatus): ToolItem {
  const call = { title: COMMAND, toolName: "shell", kind: "execute" as const, ...runAt(status), content: [], rawInput: { command: COMMAND }, rawOutput: null, subagentId: null, tail: TAIL, startedAt: 1000 }
  return { type: "tool", key: toolKey(CALL), id: CALL, early: null, call }
}

function backgroundTask(state: string, output?: string): Partial<ChatSession> {
  const task: TaskReport = { sessionId: SESSION, taskId: TASK, toolCallId: CALL, command: COMMAND, state, ...(output !== undefined && { output }) }
  return { entities: { [`task:${TASK}`]: { type: "task", key: `task:${TASK}`, task } } }
}

const running = (): Partial<ChatSession> => ({ entities: { [toolKey(CALL)]: shellItem("in_progress") } })

/** The sheet of `shell` over a ready session holding `fields` and offering `features`, whose server answers a move with `moved`. */
async function renderSheet(fields: Partial<ChatSession>, features: string[], shell: ShellTarget, moved: () => Promise<string> = async () => TASK) {
  const store: AppStore = openStore(sessionWith([], fields), features)
  const calls = {
    backgroundShell: jest.fn<AppState["backgroundShell"]>(moved),
    stopShell: jest.fn<AppState["stopShell"]>(async () => {}),
    stopChild: jest.fn<AppState["stopChild"]>(async () => {}),
    taskOutput: jest.fn<AppState["taskOutput"]>(() => new Promise(() => undefined)),
  }
  store.setState(calls)
  const open = jest.fn<(sheet: ChatSheet) => void>()
  const show = jest.fn<(site: CallSite) => void>()
  await render(
    <StoreContext value={store}>
      <OpenSheet value={open}>
        <ShowCallInChat value={show}>
          <ShellSheet sessionId={SESSION} shell={shell} ready onClose={jest.fn()} />
        </ShowCallInChat>
      </OpenSheet>
    </StoreContext>
  )
  return { store, calls, open, show }
}

async function openMenu() {
  await fireEvent.press(screen.getByRole("button", { name: SHELL_COMMAND_ACTIONS }))
}

test("a command running in its turn shows what it prints, that the turn waits for it, and how long it runs", async () => {
  const { store } = await renderSheet(running(), [], ROOT_SHELL)
  expect(screen.getAllByTestId("output-box")).toHaveLength(1)
  expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(TAIL)
  expect(screen.getByLabelText(FOREGROUND_TIP)).toBeOnTheScreen()
  expect(within(screen.getByTestId("output-box-status")).getByTestId("output-box-clock")).toBeOnTheScreen()
  expect(store.getState().sideViews[SESSION]).toEqual({ kind: "shell", ...ROOT_SHELL })
})

test("a running command moves to the background where the server offers it, and the sheet follows its task", async () => {
  const { calls, open } = await renderSheet(running(), [SHELL_CONTROL_FEATURE], ROOT_SHELL)
  await openMenu()
  await fireEvent.press(screen.getByTestId("shell-to-background"))
  expect(calls.backgroundShell).toHaveBeenCalledWith(SESSION, { toolCallId: CALL })
  expect(open).toHaveBeenLastCalledWith({ kind: "shell", shell: { ...ROOT_SHELL, taskId: TASK } })
})

test("a move the server refuses says why in plain words", async () => {
  await renderSheet(running(), [SHELL_CONTROL_FEATURE], ROOT_SHELL, () => Promise.reject(new RequestError(INVALID_REQUEST, "refused", { details: "no slot", kind: "stayed" })))
  await openMenu()
  await fireEvent.press(screen.getByTestId("shell-to-background"))
  expect(await screen.findByText(SHELL_CONFLICTS.stayed)).toBeOnTheScreen()
})

test("a running command stops by its call once the reader confirms", async () => {
  const alert = jest.spyOn(Alert, "alert").mockImplementation(() => {})
  const { calls } = await renderSheet(running(), [SHELL_CONTROL_FEATURE], ROOT_SHELL)
  await openMenu()
  await fireEvent.press(screen.getByTestId("stop-shell"))
  expect(alert).toHaveBeenCalledWith(STOP_COMMAND, STOP_FOREGROUND_KEEPS, expect.anything())
  expect(calls.stopShell).not.toHaveBeenCalled()
  await act(async () => alert.mock.calls[0][2]?.at(-1)?.onPress?.())
  expect([calls.stopShell.mock.calls, calls.stopChild.mock.calls]).toEqual([[[SESSION, { toolCallId: CALL }]], []])
})

test("a server that cannot stop or move a command offers only its copies", async () => {
  await renderSheet(running(), [], ROOT_SHELL)
  await openMenu()
  expect(screen.getByTestId("shell-copy-command")).toBeOnTheScreen()
  expect(screen.queryByTestId("shell-to-background")).toBeNull()
  expect(screen.queryByTestId("stop-shell")).toBeNull()
})

test("a background command reads what it printed so far as the sheet opens, shows it live, and stops through its task", async () => {
  const alert = jest.spyOn(Alert, "alert").mockImplementation(() => {})
  const fields = { ...backgroundTask("running"), taskOutputs: { [TASK]: { invocationId: "inv", toolCallId: CALL, tail: TAIL, bytes: TAIL.length } } }
  const { calls } = await renderSheet(fields, [TASK_OUTPUT_FEATURE], { ...ROOT_SHELL, taskId: TASK })
  expect(calls.taskOutput).toHaveBeenCalledWith(SESSION, { taskId: TASK })
  expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(TAIL)
  expect(screen.getByLabelText(BACKGROUND)).toBeOnTheScreen()
  await openMenu()
  await fireEvent.press(screen.getByTestId("stop-shell"))
  expect(alert).toHaveBeenCalledWith(STOP_COMMAND, STOP_KEEPS.task, expect.anything())
  await act(async () => alert.mock.calls[0][2]?.at(-1)?.onPress?.())
  expect(calls.stopChild).toHaveBeenCalledWith(SESSION, TASK, "task")
})

test("a background command says its output shows once it ends where the server sends none live, then shows its report", async () => {
  const { store } = await renderSheet(backgroundTask("running"), [], { ...ROOT_SHELL, taskId: TASK })
  expect(screen.getByTestId("shell-note")).toHaveTextContent(new RegExp(LIVE_OUTPUT_UNAVAILABLE))
  await act(async () => store.setState({ sessions: { [SESSION]: { ...store.getState().sessions[SESSION]!, ...backgroundTask("completed", REPORT) } } }))
  expect(screen.queryByTestId("shell-note")).toBeNull()
  await waitFor(() => expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(REPORT))
})

test("a command that ends shows its filtered result in the same box, all it printed a switch away and in the copy", async () => {
  const { store } = await renderSheet(running(), [], ROOT_SHELL)
  const box = screen.getByTestId("output-box")
  const item = shellItem("completed")
  const ended = { ...item, call: { ...item.call, structured: { output: { Shell: SHELL_RESULT } } } }
  await act(async () => store.setState({ sessions: { [SESSION]: { ...store.getState().sessions[SESSION]!, entities: { [toolKey(CALL)]: ended } } } }))
  await waitFor(() => expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(FILTERED))
  expect(screen.getByTestId("output-box")).toBe(box)
  await fireEvent.press(screen.getByTestId("output-box-raw"))
  expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(new RegExp(`^${RAW_LINE}\\s+${FILTERED}$`))
  await openMenu()
  await fireEvent.press(screen.getByTestId("shell-copy-output"))
  expect(setStringAsync).toHaveBeenCalledWith(RAW_OUT)
})

test.each<[string, Partial<ChatSession>, ShellTarget, CallSite]>([
  ["the session's own", running(), ROOT_SHELL, { lane: null, keys: [toolKey(CALL)], expand: true }],
  ["a child's", { subagents: [CHILD] }, { callId: CALL, lane: CHILD.id }, { lane: CHILD.id, keys: [toolKey(CALL)], expand: true }],
])("Show in chat takes a command in %s conversation to its call there", async (_conversation, fields, shell, site) => {
  const { show } = await renderSheet(fields, [], shell)
  await fireEvent.press(screen.getByRole("button", { name: SHOW_IN_CHAT }))
  expect(show).toHaveBeenCalledWith(site)
})
