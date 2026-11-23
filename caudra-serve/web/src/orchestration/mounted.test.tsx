import { afterEach, expect, mock, test } from "bun:test"
import { readFileSync } from "node:fs"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { DOCK_REASONS } from "@/chat/children/words"
import { taskListResultSchema } from "@/sessions/meta"
import { FROM_AGENT_TEXT, GUIDANCE_RETURNED_TEXT } from "@/composer/task-lanes"
import { createAppStore, returnedOf, StoreContext, type AppState } from "@/store"
import { Guide } from "./guide"

const SESSION = "parent"
const HALF_WRITTEN = "Also check"
const GIVEN_BACK = ["the error path", "the retry count"]
const fixture = (name: string) =>
  JSON.parse(
    readFileSync(new URL(`../sessions/fixtures/acp/${name}.json`, import.meta.url), "utf8")
  )
const task = taskListResultSchema.parse(fixture("task-list-result")).tasks[0]
const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

function store() {
  return createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined
  })
}

function mount(node: ReactNode) {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() => root.render(node))
  return { container }
}

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

test("Enter guides once and a server refusal keeps the draft for correction", async () => {
  const app = store()
  const reply = Promise.withResolvers<never>()
  const guide = mock<AppState["guideTask"]>(() => reply.promise)
  app.setState({ guideTask: guide })
  const { container } = mount(
    <StoreContext.Provider value={app}>
      <Guide sessionId={SESSION} taskId={task.task_id} reason={null} />
    </StoreContext.Provider>
  )
  const input = container.querySelector("textarea")!
  const setValue = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!
  act(() => {
    setValue.call(input, "Check the error path")
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  act(() => input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })))
  expect(guide.mock.calls).toEqual([[SESSION, task.task_id, "Check the error path", false]])
  expect(input.disabled).toBe(true)
  await act(async () => {
    reply.reject(new Error("This task already settled"))
  })
  expect(container.querySelector('[role="alert"]')?.textContent).toBe("This task already settled")
  expect(input.value).toBe("Check the error path")
  expect(input.disabled).toBe(false)
})

test("guidance its task gave back joins the draft after a blank line and says so", () => {
  const app = store()
  const { container } = mount(
    <StoreContext.Provider value={app}>
      <Guide sessionId={SESSION} taskId={task.task_id} reason={null} />
    </StoreContext.Provider>
  )
  const input = container.querySelector("textarea")!
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, HALF_WRITTEN)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })

  act(() =>
    app.getState().receiveTaskQueue({
      sessionId: SESSION, taskId: task.task_id, revision: 2, delivery: "separate", items: [], withdrawn: GIVEN_BACK.map((text, at) => ({ id: `g${at}`, text })),
    })
  )

  expect(input.value).toBe([HALF_WRITTEN, ...GIVEN_BACK].join("\n\n"))
  expect(container.querySelector('[data-testid="guidance-returned"]')?.textContent).toBe(GUIDANCE_RETURNED_TEXT)
  expect(returnedOf(app.getState(), SESSION, task.task_id)).toBeUndefined()
})

test("a subagent's composer lists its waiting guidance over the field", () => {
  const app = store()
  app.getState().receiveTaskQueues(SESSION, [
    { taskId: task.task_id, revision: 1, delivery: "separate", items: [{ id: "a1", text: HALF_WRITTEN, editing: false, lane: "steer", fromAgent: true }] },
  ])
  const { container } = mount(
    <StoreContext.Provider value={app}>
      <Guide sessionId={SESSION} taskId={task.task_id} reason={null} />
    </StoreContext.Provider>
  )

  expect(container.querySelector('[data-testid="task-guidance"]')?.textContent).toBe(`${HALF_WRITTEN}${FROM_AGENT_TEXT}`)
})

test("a composer that cannot guide keeps its field, disabled, over the one line saying why", () => {
  const { container } = mount(
    <StoreContext.Provider value={store()}>
      <Guide sessionId={SESSION} taskId={task.task_id} reason={DOCK_REASONS.past} />
    </StoreContext.Provider>
  )

  expect(container.querySelector("textarea")?.disabled).toBe(true)
  expect(container.querySelector('[data-testid="child-composer-reason"]')?.textContent).toBe(DOCK_REASONS.past)
  expect(container.querySelector<HTMLButtonElement>('[data-testid="guide-send"]')?.disabled).toBe(true)
})

test.each<[string, KeyboardEventInit, boolean, number]>([
  ["Ctrl+Shift+Enter", { ctrlKey: true, shiftKey: true }, true, 0],
  ["Cmd+Shift+Enter", { metaKey: true, shiftKey: true }, true, 0],
  ["Ctrl+Enter", { ctrlKey: true }, false, 1],
  ["Shift+Enter", { shiftKey: true }, false, 0],
])("%s in a subagent's composer asks to replace its turn: %p", (_, modifiers, replaces, guides) => {
  const app = store()
  const guide = mock<AppState["guideTask"]>(() => new Promise(() => undefined))
  app.setState({ guideTask: guide })
  const { container } = mount(
    <StoreContext.Provider value={app}>
      <Guide sessionId={SESSION} taskId={task.task_id} reason={null} />
    </StoreContext.Provider>
  )
  const input = container.querySelector("textarea")!
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, "Start over")
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  act(() => input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, ...modifiers })))

  expect(container.querySelector('[aria-label="Confirm replacement"]') !== null).toBe(replaces)
  expect(guide.mock.calls.length).toBe(guides)
})
