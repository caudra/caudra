import { afterEach, expect, mock, test } from "bun:test"
import { readFileSync } from "node:fs"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { emptySession } from "@/chat/reducer"
import { taskListResultSchema, taskTranscriptResultSchema } from "@/sessions/meta"
import { createAppStore, StoreContext, type AppState } from "@/store"
import { Guide } from "./guide"
import { Transcript } from "./transcript"

const SESSION = "parent"
const fixture = (name: string) =>
  JSON.parse(
    readFileSync(new URL(`../sessions/fixtures/acp/${name}.json`, import.meta.url), "utf8")
  )
const task = taskListResultSchema.parse(fixture("task-list-result")).tasks[0]
const page = taskTranscriptResultSchema.parse(fixture("task-transcript-result"))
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
  return { container, render: (next: ReactNode) => act(() => root.render(next)) }
}

function button(container: HTMLElement, label: string) {
  const button = [...container.querySelectorAll("button")].find(
    (button) => button.textContent === label
  )
  expect(button).toBeDefined()
  return button!
}

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

test("transcript pages replace each other, refresh generated IDs, and leave the parent alone", async () => {
  const app = store()
  const parent = emptySession(SESSION, "/project")
  const read = mock(async (_session: string, _task: string, cursor: number) => ({
    ...page,
    updates: page.updates.map((update) => ({ ...update, messageId: crypto.randomUUID() })),
    nextCursor: cursor === 0 ? 50 : null
  }))
  app.setState({ taskTranscript: read, sessions: { [SESSION]: parent } })
  const node = (revision: number) => (
    <StoreContext.Provider value={app}>
      <Transcript sessionId={SESSION} taskId={task.task_id} revision={revision} />
    </StoreContext.Provider>
  )
  const { container, render } = mount(node(0))
  await act(async () => {})
  expect(read.mock.calls).toEqual([[SESSION, task.task_id, 0]])
  expect(container.querySelectorAll('[data-testid="agent-message"]').length).toBe(1)
  await act(async () => button(container, "Load later").click())
  expect(read.mock.calls[1]).toEqual([SESSION, task.task_id, 50])
  expect(button(container, "Load later").disabled).toBe(true)
  expect(container.textContent).toContain("starting at 51")
  await act(async () => render(node(1)))
  expect(read.mock.calls[2]).toEqual([SESSION, task.task_id, 50])
  expect(container.querySelectorAll('[data-testid="agent-message"]').length).toBe(1)
  await act(async () => button(container, "Load earlier").click())
  expect(read.mock.calls[3]).toEqual([SESSION, task.task_id, 0])
  expect(button(container, "Load earlier").disabled).toBe(true)
  expect(app.getState().sessions[SESSION]).toBe(parent)
  expect(container.textContent).not.toContain("Fork from here")
})

test("Enter guides once and a server refusal keeps the draft for correction", async () => {
  const app = store()
  const reply = Promise.withResolvers<never>()
  const guide = mock<AppState["guideTask"]>(() => reply.promise)
  app.setState({ guideTask: guide })
  const { container } = mount(
    <StoreContext.Provider value={app}>
      <Guide sessionId={SESSION} task={task} disabled={false} refresh={() => undefined} />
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
