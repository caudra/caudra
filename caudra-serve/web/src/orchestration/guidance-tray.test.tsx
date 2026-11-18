import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TASK_QUEUE_CHANGED, TASK_QUEUE_FEATURE, TASK_QUEUE_LIST, TASK_QUEUE_REFUSAL_TEXTS, type TaskQueue, type TaskQueueItem } from "@/acp/controls"
import { DISMISS_LABEL, EDIT_CANCEL, EDIT_SAVE, EDITING_TEXT, positionLabel, sectionHeading } from "@/composer/lanes"
import { FROM_AGENT_TEXT, GUIDANCE_ROW_MENU_LABEL } from "@/composer/task-lanes"
import { controlsOf, StoreContext, type AppStore } from "@/store"
import { listing, opened, REVISION, SESSION, until, type OwnerAgent } from "#web/test/owner-agent"
import { GuidanceTray } from "./guidance-tray"

const TASK = "task-3"
const ROW = '[data-testid="task-guidance"]'
const NOTICE = '[data-testid="guidance-notice"]'
const ANNOUNCEMENT = '[data-testid="guidance-announcement"]'
const EDITOR = '[data-testid="task-guidance-editor"] textarea'
const TASK_QUEUE_REPLACE = "_caudra/task/queue/replace"
const TASK_QUEUE_MOVE = "_caudra/task/queue/move"
const TASK_QUEUE_EDIT = "_caudra/task/queue/edit"
const TASK_QUEUE_REMOVE = "_caudra/task/queue/remove"
const EDITED = "skip the flaky suite"
const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

function guidance(id: string, overrides: Partial<TaskQueueItem> = {}): TaskQueueItem {
  return { id, text: `say ${id}`, editing: false, lane: "steer", fromAgent: false, ...overrides }
}

function held(items: TaskQueueItem[], revision = REVISION): TaskQueue {
  return { taskId: TASK, revision, delivery: "separate", items }
}

/** Mine, the agent's, then two more of mine, and one replacing the turn. */
const LISTED = held([guidance("v1"), guidance("v2", { fromAgent: true }), guidance("v3"), guidance("v4"), guidance("v5", { lane: "replacing" })])

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function tray(listed = LISTED, ready = true, returnFocus = () => undefined): Promise<{ container: HTMLElement; agent: OwnerAgent; store: AppStore }> {
  const agent = listing([TASK_QUEUE_FEATURE])
  agent.answers[TASK_QUEUE_LIST] = { tasks: [listed] }
  const [store] = await opened(agent)
  await store.getState().refreshQueue(SESSION)
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <GuidanceTray sessionId={SESSION} taskId={TASK} ready={ready} returnFocus={returnFocus} />
      </StoreContext.Provider>
    )
  )
  return { container, agent, store }
}

const nextFrame = () => act(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())))
const announced = (container: HTMLElement) => container.querySelector(ANNOUNCEMENT)?.textContent

const rows = (container: HTMLElement) => [...container.querySelectorAll<HTMLElement>(ROW)]
const byText = (container: HTMLElement, text: string) => rows(container).find((row) => row.textContent?.includes(text))!

function press(target: HTMLElement, key: string, modifiers: Partial<KeyboardEventInit> = {}) {
  act(() => void target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...modifiers })))
}

test("the tray shows Replacing then Guide, and the agent's guidance only to read", async () => {
  const { container } = await tray()
  const agents = byText(container, "say v2")

  expect([...container.querySelectorAll("h4")].map((heading) => heading.textContent)).toEqual([sectionHeading("replacing", 1), sectionHeading("guide", 4)])
  expect(agents.textContent).toContain(FROM_AGENT_TEXT)
  expect(agents.querySelector(`[aria-label="${GUIDANCE_ROW_MENU_LABEL}"]`)).toBeNull()
  expect(agents.querySelector("[data-draggable]")).toBeNull()
  expect(byText(container, "say v3").querySelector(`[aria-label="${GUIDANCE_ROW_MENU_LABEL}"]`)).not.toBeNull()
  expect(byText(container, "say v3").querySelector("[data-draggable]")).not.toBeNull()
})

test("guidance open in the TUI says so and offers nothing", async () => {
  const { container } = await tray(held([guidance("w1", { editing: true }), guidance("w2")]))

  expect(byText(container, "say w1").textContent).toContain(EDITING_TEXT)
  expect(byText(container, "say w1").querySelector(`[aria-label="${GUIDANCE_ROW_MENU_LABEL}"]`)).toBeNull()
})

test("a tray that cannot send offers no menu and no drag", async () => {
  const { container } = await tray(LISTED, false)

  expect(container.querySelector(`[aria-label="${GUIDANCE_ROW_MENU_LABEL}"]`)).toBeNull()
  expect(container.querySelector("[data-draggable]")).toBeNull()
})

test("Alt+Down moves guidance one place, by its own id, at the listed revision", async () => {
  const { container, agent } = await tray()

  press(byText(container, "say v3"), "ArrowDown", { altKey: true })
  await act(async () => {})

  expect(agent.requests(TASK_QUEUE_MOVE)).toEqual([{ sessionId: SESSION, taskId: TASK, id: "v3", up: false, expectedRevision: REVISION }])
})

test("Alt+Up never moves guidance past the agent's", async () => {
  const { container, agent } = await tray()

  press(byText(container, "say v3"), "ArrowUp", { altKey: true })
  press(byText(container, "say v2"), "ArrowUp", { altKey: true })
  await act(async () => {})

  expect(agent.requests(TASK_QUEUE_MOVE)).toEqual([])
})

test("a refused change shows why until dismissed", async () => {
  const { container, agent, store } = await tray()
  agent.answers[TASK_QUEUE_REMOVE] = { outcome: { status: "notApplied", reason: "gone" }, queue: LISTED }

  await act(async () => void (await store.getState().changeTaskQueue(SESSION, TASK, { kind: "remove", id: "v1" })))
  const shown = container.querySelector(NOTICE)?.textContent
  act(() => container.querySelector<HTMLButtonElement>(`[aria-label="${DISMISS_LABEL}"]`)!.click())

  expect(shown).toContain(TASK_QUEUE_REFUSAL_TEXTS.gone)
  expect(container.querySelector(NOTICE)).toBeNull()
})

test("guidance opened for editing saves in its row", async () => {
  const { container, agent, store } = await tray()
  agent.answers[TASK_QUEUE_EDIT] = { outcome: { status: "applied" }, queue: held([guidance("v1", { text: EDITED })], REVISION + 1) }

  act(() => store.getState().editTaskGuidance(SESSION, TASK, "v1"))
  const editor = container.querySelector("textarea")!
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(editor, EDITED)
    editor.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => [...container.querySelectorAll("button")].find((button) => button.textContent === EDIT_SAVE)!.click())

  expect(agent.requests(TASK_QUEUE_EDIT)).toEqual([{ sessionId: SESSION, taskId: TASK, id: "v1", text: EDITED, expectedRevision: REVISION }])
  expect(controlsOf(store.getState(), SESSION).taskEdit).toBeNull()
  expect(rows(container).map((row) => row.textContent)).toEqual([EDITED])
})

test("a move that applied says where the guidance now waits", async () => {
  const { container, agent } = await tray()
  agent.answers[TASK_QUEUE_MOVE] = { outcome: { status: "applied" }, queue: held([guidance("v1"), guidance("v2", { fromAgent: true }), guidance("v4"), guidance("v3"), guidance("v5", { lane: "replacing" })], REVISION + 1) }

  press(byText(container, "say v3"), "ArrowDown", { altKey: true })
  await act(async () => until(() => agent.requests(TASK_QUEUE_MOVE).length === 1))
  await nextFrame()

  expect(announced(container)).toBe(positionLabel(4, 4, "guide"))
})

test("a refusal is read out", async () => {
  const { container, agent } = await tray()
  agent.answers[TASK_QUEUE_REMOVE] = { outcome: { status: "notApplied", reason: "gone" }, queue: LISTED }

  press(byText(container, "say v1"), "d")
  await act(async () => until(() => agent.requests(TASK_QUEUE_REMOVE).length === 1))
  await nextFrame()

  expect(announced(container)).toBe(TASK_QUEUE_REFUSAL_TEXTS.gone)
})

test.each([
  ["d", TASK_QUEUE_REMOVE],
  ["Delete", TASK_QUEUE_REMOVE],
  ["r", TASK_QUEUE_REPLACE],
])("%s on a row sends its change by the guidance's id", async (key, method) => {
  const { container, agent } = await tray()

  press(byText(container, "say v3"), key)
  await act(async () => until(() => agent.requests(method).length === 1))

  expect(agent.requests(method)).toEqual([{ sessionId: SESSION, taskId: TASK, id: "v3", expectedRevision: REVISION }])
})

test("d on the agent's guidance sends nothing", async () => {
  const { container, agent } = await tray()

  press(byText(container, "say v2"), "d")
  await act(async () => {})

  expect(agent.requests(TASK_QUEUE_REMOVE)).toEqual([])
})

test("Escape on a row hands focus back to the message box", async () => {
  const returnFocus = mock(() => undefined)
  const { container } = await tray(LISTED, true, returnFocus)

  press(byText(container, "say v1"), "Escape")

  expect(returnFocus).toHaveBeenCalledTimes(1)
})

test.each([
  ["Escape", (editor: HTMLTextAreaElement) => press(editor, "Escape")],
  ["Cancel", (editor: HTMLTextAreaElement) => act(() => [...editor.closest("li")!.querySelectorAll("button")].find((button) => button.textContent === EDIT_CANCEL)!.click())],
])("closing an editor with %s puts focus back on its row", async (_, close) => {
  const { container, store } = await tray()
  press(byText(container, "say v3"), "e")
  const editor = container.querySelector<HTMLTextAreaElement>(EDITOR)!

  close(editor)

  expect(controlsOf(store.getState(), SESSION).taskEdit).toBeNull()
  expect(document.activeElement).toBe(byText(container, "say v3"))
})

test("an editor whose guidance the task read hands focus to the message box and keeps the typed text", async () => {
  const returnFocus = mock(() => undefined)
  const { container, agent, store } = await tray(LISTED, true, returnFocus)
  press(byText(container, "say v3"), "e")
  const editor = container.querySelector<HTMLTextAreaElement>(EDITOR)!
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(editor, EDITED)
    editor.dispatchEvent(new Event("input", { bubbles: true }))
  })

  await act(async () => agent.push({ method: TASK_QUEUE_CHANGED, params: { sessionId: SESSION, ...held([guidance("v4")], REVISION + 1) } }))

  expect(container.querySelector(EDITOR)).toBeNull()
  expect(returnFocus).toHaveBeenCalledTimes(1)
  expect(store.getState().takeReturnedGuidance(SESSION, TASK)).toBe(EDITED)
})

test("an ended task takes its tray away", async () => {
  const { container, agent } = await tray()

  await act(async () => agent.push({ method: TASK_QUEUE_CHANGED, params: { sessionId: SESSION, ...held([], REVISION + 1), ended: true } }))

  expect(container.querySelector('[data-testid="guidance-tray"]')).toBeNull()
})
