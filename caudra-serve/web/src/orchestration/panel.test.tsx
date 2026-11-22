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
import OrchestrationPanel, { GUIDE_NEEDS_UPDATE, REFRESH, TRANSCRIPT_NEEDS_UPDATE } from "#web/orchestration/panel"
import { SWITCH_MODEL, TASK_MENU } from "#web/orchestration/task-actions"
import { IN_BACKGROUND_FACT, LIST_FEATURE } from "@/orchestration/model"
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

async function mount(path: string, session: Partial<ChatSession> = {}) {
  const store = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const listTasks = mock(async () => list)
  const retryNow = mock<AppState["retryNow"]>(async () => undefined)
  store.setState({
    chatConnection: "open",
    activeSessionId: SESSION,
    sessions: { [SESSION]: { ...emptySession(SESSION, "/project"), readiness: "ready", ...session } },
    sessionControls: { [SESSION]: { features: [LIST_FEATURE, RETRY_NOW_FEATURE, LIVE_SWITCH_FEATURE] } },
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
  expect(container.textContent).toContain(GUIDE_NEEDS_UPDATE)
  expect(container.textContent).toContain(TRANSCRIPT_NEEDS_UPDATE)
  const menu = await openMenu(container)
  expect(named(menu, '[role="menuitem"]', BACKGROUND_CHILD)).toBeUndefined()
  await press(named(menu, '[role="menuitem"]', RETRY_NOW_LABEL)!)
  expect(retryNow.mock.calls).toEqual([[SESSION, task.task_id]])
  expect(detail.textContent).toContain(RETRYING_NOW_TEXT)

  await press(named(await openMenu(container), '[role="menuitem"]', SWITCH_MODEL)!)
  expect(document.querySelector(`[role="dialog"] select[aria-label="${SWITCH_MODEL_FIELD}"]`)).not.toBeNull()
})

test("a subagent whose conversation the page holds opens it from its details", async () => {
  const agent: Subagent = { id: task.task_id, label: task.label, state: "working", tokens: null, activity: null, error: null }
  const { container, store } = await mount(`/sessions/${SESSION}?panel=tasks&task=${task.task_id}`, {
    subagents: [agent],
    childConversations: { [agent.id]: newConversation(agent.id, `${SESSION}/${agent.id}`, null, true) },
  })

  await press(named(container.querySelector<HTMLElement>('[data-testid="task-detail"]')!, "button", OPEN_CONVERSATION)!)

  expect(store.getState().openChildren[SESSION]).toBe(agent.id)
})
