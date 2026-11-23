import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { readFileSync } from "node:fs"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { LIVE_SWITCH_FEATURE, RETRY_NOW_FEATURE } from "@/acp/controls"
import { newConversation } from "@/chat/children/reconcile"
import { BACKGROUND_CHILD, CANCEL_SUBAGENT, OPEN_CONVERSATION } from "@/chat/children/words"
import { emptySession } from "@/chat/reducer"
import { OPEN_OUTPUT } from "@/chat/shell-view"
import type { ChatSession, Subagent } from "@/chat/types"
import { RETRY_NOW_LABEL, RETRYING_NOW_TEXT } from "@/controls/model"
import { SidebarProvider } from "#web/components/ui/sidebar"
import OrchestrationPanel, { COPY_TASK_ID, RECENT, REFRESH, RUNNING_ONLY, TASK_MISSING, WORKFLOW_AGENTS } from "#web/orchestration/panel"
import { SWITCH_MODEL, TASK_MENU } from "#web/orchestration/task-actions"
import { BACK_TO_TASKS, BACKGROUND, LIST_FEATURE, runKey, TRANSCRIPT_FEATURE, workflowSelection, type Task, type TaskList } from "@/orchestration/model"
import { appRouter } from "#web/router"
import { taskListResultSchema } from "@/sessions/meta"
import { createAppStore, openChildOf, StoreContext, type AppState } from "@/store"

const SESSION = "s1"
const SCROLLED = 120
const SWITCH_MODEL_FIELD = "Switch model"
const list = taskListResultSchema.parse(
  JSON.parse(readFileSync(new URL("../sessions/fixtures/acp/task-list-result.json", import.meta.url), "utf8"))
)
const [task] = list.tasks

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function mount(path: string, session: Partial<ChatSession> = {}, tasks: TaskList = list, features: string[] = []) {
  const store = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const listTasks = mock(async () => tasks)
  const retryNow = mock<AppState["retryNow"]>(async () => undefined)
  store.setState({
    chatConnection: "open",
    activeSessionId: SESSION,
    sessions: { [SESSION]: { ...emptySession(SESSION, "/project"), readiness: "ready", ...session } },
    sessionControls: { [SESSION]: { features: [LIST_FEATURE, RETRY_NOW_FEATURE, LIVE_SWITCH_FEATURE, ...features] } },
    listTasks,
    retryNow,
  } as never)
  const router = appRouter(createMemoryHistory({ initialEntries: [path] }))
  await router.load()
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <SidebarProvider>
            <OrchestrationPanel />
          </SidebarProvider>
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  return { container, listTasks, retryNow, store, router }
}

const named = (scope: ParentNode, selector: string, label: string) =>
  [...scope.querySelectorAll<HTMLElement>(selector)].find((node) => node.textContent === label)

async function press(node: HTMLElement) {
  await act(async () => {
    node.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }))
    node.click()
  })
}

async function openMenu(container: HTMLElement) {
  const trigger = container.querySelector<HTMLElement>(`button[aria-label="${TASK_MENU}"]`)!
  await act(async () => void trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  return document.querySelector<HTMLElement>('[role="menu"]')!
}

const lineageRows = (container: HTMLElement) => [...container.querySelectorAll<HTMLElement>('[aria-label="Task lineage"] > li')]
const button = (scope: ParentNode, label: string) => [...scope.querySelectorAll<HTMLElement>("button")].find((node) => node.getAttribute("aria-label") === label || node.textContent === label)

function runs(count: number, more: Partial<Task> = {}): Task[] {
  return Array.from({ length: count }, (_, index) => ({ ...task, ...more, task_id: `tsk_${index}`, invocation_id: `inv_${index}`, label: `Task ${index}`, owner: { kind: "main" }, updated_at: task.updated_at + index }))
}

test("a task row's card holds its title button, state and mode, and Refresh reads the list again", async () => {
  const { container, listTasks } = await mount(`/sessions/${SESSION}?panel=tasks`)
  const [row] = lineageRows(container)

  expect(row.querySelector("button")!.textContent).toBe(task.label)
  expect(row.textContent).toContain(task.state)
  expect(row.textContent).toContain(BACKGROUND)
  await act(async () => container.querySelector<HTMLElement>(`button[aria-label="${REFRESH}"]`)!.click())
  expect(listTasks).toHaveBeenCalledTimes(2)
})

test("a subagent's details move Cancel, Retry, the model switch and the task id into its menu", async () => {
  const { container, retryNow } = await mount(`/sessions/${SESSION}?panel=tasks&task=${task.task_id}`)
  const detail = container.querySelector<HTMLElement>('[data-testid="task-detail"]')!

  expect(named(detail, "button", CANCEL_SUBAGENT)).toBeUndefined()
  expect(named(detail, "button", OPEN_CONVERSATION)).toBeUndefined()
  const items = [...(await openMenu(container)).querySelectorAll('[role="menuitem"]')].map((item) => item.textContent)
  expect(items).toEqual(expect.arrayContaining([CANCEL_SUBAGENT, RETRY_NOW_LABEL, SWITCH_MODEL, COPY_TASK_ID]))
  expect(items).not.toContain(BACKGROUND_CHILD)
  await press(named(await openMenu(container), '[role="menuitem"]', RETRY_NOW_LABEL)!)
  expect(retryNow.mock.calls).toEqual([[SESSION, task.task_id]])
  expect(detail.textContent).toContain(RETRYING_NOW_TEXT)

  await press(named(await openMenu(container), '[role="menuitem"]', SWITCH_MODEL)!)
  expect(document.querySelector(`[role="dialog"] select[aria-label="${SWITCH_MODEL_FIELD}"]`)).not.toBeNull()
})

test("a link to a subagent opens its conversation once, closing it and a refresh do not open it again, and its details open it again", async () => {
  const linked = { ...task, task_id: "task-linked" }
  const agent: Subagent = { id: linked.task_id, label: linked.label, state: "working", tokens: null, activity: null, error: null }
  const { container, store, router } = await mount(`/sessions/${SESSION}?panel=tasks`, {
    subagents: [agent],
    childConversations: { [agent.id]: newConversation(agent.id, `${SESSION}/${agent.id}`, null, true) },
  }, { ...list, tasks: [linked] })
  await act(async () => router.navigate({ to: ".", search: { panel: "tasks", task: linked.task_id }, state: { openTask: true } }))
  const opened = openChildOf(store.getState(), SESSION)

  act(() => store.getState().openChild(SESSION, null))
  await act(async () => router.navigate({ to: ".", search: { panel: "tasks" } }))
  await act(async () => container.querySelector<HTMLElement>(`button[aria-label="${REFRESH}"]`)!.click())
  await act(async () => router.navigate({ to: ".", search: { panel: "tasks", task: linked.task_id } }))
  const afterRefresh = openChildOf(store.getState(), SESSION)
  await press(named(container.querySelector<HTMLElement>('[data-testid="task-detail"]')!, "button", OPEN_CONVERSATION)!)

  expect(opened).toBe(agent.id)
  expect(afterRefresh).toBeNull()
  expect(openChildOf(store.getState(), SESSION)).toBe(agent.id)
  expect(named(container.querySelector<HTMLElement>('[data-testid="task-detail"]')!, "button", OPEN_CONVERSATION)).toBeUndefined()
})

test("Back returns to where the list was scrolled, with focus on the row that opened the details", async () => {
  const listed = runs(8)
  const { container } = await mount(`/sessions/${SESSION}?panel=tasks`, {}, { ...list, tasks: listed })
  const scroll = () => container.querySelector<HTMLElement>('[data-testid="task-scroll"]')!
  scroll().scrollTop = SCROLLED
  await press(button(lineageRows(container)[3], listed[3].label)!)
  expect(container.querySelector('[data-testid="task-detail"]')).not.toBeNull()

  await press(button(container, BACK_TO_TASKS)!)

  expect(scroll().scrollTop).toBe(SCROLLED)
  expect(document.activeElement?.textContent).toBe(listed[3].label)
})

test("a row opens its own run, though an older one shares its task", async () => {
  const [newest] = runs(1)
  const older = { ...newest, invocation_id: "inv_older", label: "Earlier run", created_at: newest.created_at - 1 }
  const { container, router } = await mount(`/sessions/${SESSION}?panel=tasks`, {}, { ...list, tasks: [newest, older] })

  await press(button(container, older.label)!)

  expect(router.state.location.search).toMatchObject({ task: older.invocation_id })
  expect(container.querySelector("header h2")?.textContent).toBe(older.label)
})

test("a task the list no longer holds says so, under the way back", async () => {
  const { container } = await mount(`/sessions/${SESSION}?panel=tasks&task=tsk_gone`)

  expect(container.textContent).toContain(TASK_MISSING)
  expect(button(container, BACK_TO_TASKS)).toBeDefined()
})

test("settled branches fold under Recent past five, and Running hides them", async () => {
  const settled = runs(6, { state: "completed" })
  const { container } = await mount(`/sessions/${SESSION}?panel=tasks`, {}, { ...list, tasks: [...settled, { ...task, owner: { kind: "main" } }] })

  expect(lineageRows(container).map((row) => row.querySelector("button")!.textContent)).toEqual([task.label])
  expect(button(container, `${RECENT} (${settled.length})`)).toBeDefined()
  await press(button(container, RUNNING_ONLY)!)
  expect(button(container, `${RECENT} (${settled.length})`)).toBeUndefined()
})

test("a settled subagent the page never saw opens its own run from the list", async () => {
  const settled = { ...task, state: "succeeded", background: false }
  const key = runKey({ taskId: settled.task_id, invocationId: settled.invocation_id })
  const { container, store } = await mount(`/sessions/${SESSION}?panel=tasks`, {}, { ...list, tasks: [settled] }, [TRANSCRIPT_FEATURE])

  await press(container.querySelector<HTMLElement>('[aria-label="Task lineage"] button')!)

  expect(openChildOf(store.getState(), SESSION)).toBe(key)
  expect(store.getState().sessions[SESSION].childConversations[key]?.run).toEqual({ taskId: settled.task_id, invocationId: settled.invocation_id })
})

test("a workflow's agent opens its conversation, and the workflow keeps its details", async () => {
  const [workflow] = list.workflows
  const rostered = { ...list, workflows: [{ ...workflow, roster: [{ task_id: task.task_id, label: task.label }] }] }
  const agent: Subagent = { id: task.task_id, label: task.label, state: "working", tokens: null, activity: null, error: null }
  const { container, store } = await mount(`/sessions/${SESSION}?panel=tasks&task=${workflowSelection(workflow)}`, { subagents: [agent] }, rostered)

  expect(openChildOf(store.getState(), SESSION)).toBeNull()
  await press([...container.querySelectorAll<HTMLElement>("button")].find((button) => button.textContent?.startsWith(WORKFLOW_AGENTS))!)
  await press(named(container.querySelector<HTMLElement>('[aria-label="Workflow agents"]')!, "button", task.label)!)

  expect(openChildOf(store.getState(), SESSION)).toBe(agent.id)
})

test("a shell task a link selects keeps its details in the panel, and opens its output on asking, by its call in the conversation of the child that ran it", async () => {
  const shell = { ...task, kind: "shell", background: true, task_id: "shell-1", invocation_id: "inv-shell", call_id: "call-shell", owner: { kind: "child", invocation_id: task.invocation_id } }
  const { container, store } = await mount(`/sessions/${SESSION}?panel=tasks&task=${shell.task_id}`, {}, { ...list, tasks: [task, shell] }, [TRANSCRIPT_FEATURE])
  const linked = store.getState().sideViews[SESSION]

  await act(async () => [...container.querySelectorAll<HTMLElement>('[data-testid="task-detail"] button')].find((button) => button.textContent === OPEN_OUTPUT)!.click())

  expect(linked).toBeUndefined()
  expect(openChildOf(store.getState(), SESSION)).toBeNull()
  expect(store.getState().sideViews[SESSION]).toEqual({ kind: "shell", callId: shell.call_id, lane: task.task_id, taskId: shell.task_id })
})
