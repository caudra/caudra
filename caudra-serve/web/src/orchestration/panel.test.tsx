import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { readFileSync } from "node:fs"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { LIVE_SWITCH_FEATURE, RETRY_NOW_FEATURE } from "@/acp/controls"
import { newConversation } from "@/chat/children/reconcile"
import { BACKGROUND_CHILD, OPEN_CONVERSATION } from "@/chat/children/words"
import { emptySession } from "@/chat/reducer"
import type { ChatSession, Subagent } from "@/chat/types"
import { RETRY_NOW_LABEL, RETRYING_NOW_TEXT } from "@/controls/model"
import { SidebarProvider } from "#web/components/ui/sidebar"
import OrchestrationPanel, { REFRESH, WORKFLOW_AGENTS } from "#web/orchestration/panel"
import { SWITCH_MODEL, TASK_MENU } from "#web/orchestration/task-actions"
import { IN_BACKGROUND_FACT, LIST_FEATURE, runKey, TRANSCRIPT_FEATURE, workflowSelection, type TaskList } from "@/orchestration/model"
import { appRouter } from "#web/router"
import { taskListResultSchema } from "@/sessions/meta"
import { createAppStore, StoreContext, type AppState } from "@/store"

const SESSION = "s1"
const CANCEL_SUBAGENT = "Cancel subagent"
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
  return { container, listTasks, retryNow, store }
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

test("a task row is one button with its state and one line of facts, and Refresh reads the list again", async () => {
  const { container, listTasks } = await mount(`/sessions/${SESSION}?panel=tasks`)
  const row = container.querySelector<HTMLElement>('[aria-label="Task lineage"] button')!

  expect(row.textContent).toContain(task.label)
  expect(row.textContent).toContain(task.state)
  expect(row.textContent).toContain(IN_BACKGROUND_FACT)
  await act(async () => container.querySelector<HTMLElement>(`button[aria-label="${REFRESH}"]`)!.click())
  expect(listTasks).toHaveBeenCalledTimes(2)
})

test("a subagent's details keep Cancel in reach and move Retry and the model switch into its menu", async () => {
  const { container, retryNow } = await mount(`/sessions/${SESSION}?panel=tasks&task=${task.task_id}`)
  const detail = container.querySelector<HTMLElement>('[data-testid="task-detail"]')!

  expect(named(detail, "button", CANCEL_SUBAGENT)).toBeDefined()
  expect(named(detail, "button", OPEN_CONVERSATION)).toBeUndefined()
  expect(named(detail, "button", RETRY_NOW_LABEL)).toBeUndefined()
  const menu = await openMenu(container)
  expect(named(menu, '[role="menuitem"]', BACKGROUND_CHILD)).toBeUndefined()
  await press(named(menu, '[role="menuitem"]', RETRY_NOW_LABEL)!)
  expect(retryNow.mock.calls).toEqual([[SESSION, task.task_id]])
  expect(detail.textContent).toContain(RETRYING_NOW_TEXT)

  await press(named(await openMenu(container), '[role="menuitem"]', SWITCH_MODEL)!)
  expect(document.querySelector(`[role="dialog"] select[aria-label="${SWITCH_MODEL_FIELD}"]`)).not.toBeNull()
})

test("a link to a subagent opens its conversation once, closing it does not open it again, and its details open it again", async () => {
  const linked = { ...task, task_id: "task-linked" }
  const agent: Subagent = { id: linked.task_id, label: linked.label, state: "working", tokens: null, activity: null, error: null }
  const { container, store } = await mount(`/sessions/${SESSION}?panel=tasks&task=${linked.task_id}`, {
    subagents: [agent],
    childConversations: { [agent.id]: newConversation(agent.id, `${SESSION}/${agent.id}`, null, true) },
  }, { ...list, tasks: [linked] })
  const opened = store.getState().openChildren[SESSION]

  act(() => store.getState().openChild(SESSION, null))
  await act(async () => container.querySelector<HTMLElement>(`button[aria-label="${REFRESH}"]`)!.click())
  const afterRefresh = store.getState().openChildren[SESSION]
  await press(named(container.querySelector<HTMLElement>('[data-testid="task-detail"]')!, "button", OPEN_CONVERSATION)!)

  expect(opened).toBe(agent.id)
  expect(afterRefresh).toBeUndefined()
  expect(store.getState().openChildren[SESSION]).toBe(agent.id)
})

test("a settled subagent the page never saw opens its own run from the list", async () => {
  const settled = { ...task, state: "succeeded", background: false }
  const key = runKey({ taskId: settled.task_id, invocationId: settled.invocation_id })
  const { container, store } = await mount(`/sessions/${SESSION}?panel=tasks`, {}, { ...list, tasks: [settled] }, [TRANSCRIPT_FEATURE])

  await press(container.querySelector<HTMLElement>('[aria-label="Task lineage"] button')!)

  expect(store.getState().openChildren[SESSION]).toBe(key)
  expect(store.getState().sessions[SESSION].childConversations[key]?.run).toEqual({ taskId: settled.task_id, invocationId: settled.invocation_id })
})

test("a workflow's agent opens its conversation, and the workflow keeps its details", async () => {
  const [workflow] = list.workflows
  const rostered = { ...list, workflows: [{ ...workflow, roster: [{ task_id: task.task_id, label: task.label }] }] }
  const agent: Subagent = { id: task.task_id, label: task.label, state: "working", tokens: null, activity: null, error: null }
  const { container, store } = await mount(`/sessions/${SESSION}?panel=tasks&task=${workflowSelection(workflow)}`, { subagents: [agent] }, rostered)

  expect(store.getState().openChildren[SESSION]).toBeUndefined()
  await press([...container.querySelectorAll<HTMLElement>("button")].find((button) => button.textContent?.startsWith(WORKFLOW_AGENTS))!)
  await press(named(container.querySelector<HTMLElement>('[aria-label="Workflow agents"]')!, "button", task.label)!)

  expect(store.getState().openChildren[SESSION]).toBe(agent.id)
})

test("a shell task keeps its details in the panel and opens no conversation", async () => {
  const shell = { ...task, kind: "shell", background: false }
  const { container, store } = await mount(`/sessions/${SESSION}?panel=tasks&task=${shell.task_id}`, {}, { ...list, tasks: [shell] }, [TRANSCRIPT_FEATURE])

  expect(container.querySelector('[data-testid="task-detail"]')).not.toBeNull()
  expect(store.getState().openChildren[SESSION]).toBeUndefined()
})
