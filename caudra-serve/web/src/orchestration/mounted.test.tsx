import { afterEach, expect, mock, test } from "bun:test"
import { readFileSync } from "node:fs"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { PROTOCOL_VERSION, type AnyMessage } from "@agentclientprotocol/sdk"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"

import { emptySession } from "@/chat/reducer"
import {
  taskListResultSchema,
  taskTranscriptResultSchema,
  taskTranscriptSavedSchema
} from "@/sessions/meta"
import { FROM_AGENT_TEXT, GUIDANCE_RETURNED_TEXT } from "@/composer/task-lanes"
import { createAppStore, returnedOf, StoreContext, type AppState, type StoreDeps } from "@/store"
import { Guide } from "./guide"
import { Transcript } from "./transcript"
import { appRouter } from "#web/router"
import { OPEN_IMAGE } from "#web/media/row"
import { TRANSCRIPT_FEATURE, TRANSCRIPT_TAIL_FEATURE, type TranscriptPosition } from "@/orchestration/model"

const SESSION = "parent"
const HALF_WRITTEN = "Also check"
const GIVEN_BACK = ["the error path", "the retry count"]
const fixture = (name: string) =>
  JSON.parse(
    readFileSync(new URL(`../sessions/fixtures/acp/${name}.json`, import.meta.url), "utf8")
  )
const task = taskListResultSchema.parse(fixture("task-list-result")).tasks[0]
const page = taskTranscriptResultSchema.parse(fixture("task-transcript-result"))
const saved = taskTranscriptSavedSchema.parse(fixture("task-transcript-saved")).event
const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

function store(overrides: Partial<StoreDeps> = {}) {
  return createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
    ...overrides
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
  const read = mock(async (_session: string, _task: string, cursor: TranscriptPosition) =>
    taskTranscriptResultSchema.parse({
      taskId: page.taskId,
      invocationId: page.invocationId,
      updates: page.updates.map((update) => ({ ...update, messageId: crypto.randomUUID() })),
      nextCursor: cursor === 0 ? 50 : null
    })
  )
  app.setState({ taskTranscript: read, sessions: { [SESSION]: parent } })
  const node = (revision: number) => (
    <StoreContext.Provider value={app}>
      <Transcript
        sessionId={SESSION}
        taskId={task.task_id}
        invocationId={task.invocation_id}
        revision={revision}
      />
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

test.each([["paged", []], ["tail", [TRANSCRIPT_TAIL_FEATURE]]])("an image in a %s saved transcript opens in the viewer", async (_view, serverFeatures) => {
  const app = store()
  app.setState({
    serverFeatures,
    sessions: { [SESSION]: emptySession(SESSION, "/project") },
    taskTranscript: async () => ({
      ...page,
      updates: [{ ...page.updates[0], content: { type: "image", data: btoa("chart"), mimeType: "image/png" } }]
    })
  })
  const { container } = mount(
    <RouterContextProvider router={appRouter(createMemoryHistory({ initialEntries: ["/"] }))}>
      <StoreContext.Provider value={app}>
        <Transcript sessionId={SESSION} taskId={page.taskId} invocationId={page.invocationId} revision={0} />
      </StoreContext.Provider>
    </RouterContextProvider>
  )
  await act(async () => {})
  const image = container.querySelector<HTMLButtonElement>(`button[aria-label^="${OPEN_IMAGE}"]`)
  expect(image).not.toBeNull()
  await act(async () => {
    image!.click()
    await import("#web/media/lightbox")
  })
  await act(async () => {})
  expect(document.querySelector('[role="dialog"]')?.textContent).toContain(image!.getAttribute("aria-label")!.slice(OPEN_IMAGE.length))
})

test("tail view prepends history, follows only matching saves, and resets for a replacement invocation", async () => {
  const app = store()
  const parent = emptySession(SESSION, "/project")
  let total = 52
  let invocationId = page.invocationId
  const read = mock(async (_session: string, _task: string, position: TranscriptPosition) => ({
    ...page,
    invocationId,
    total,
    prevCursor: position === 0 ? null : 0,
    nextCursor: position === 0 ? 50 : null,
    updates: [
      {
        ...page.updates[1],
        messageId: crypto.randomUUID(),
        content: {
          type: "text",
          text: position === 0 ? "First saved message" : `Latest saved message ${total}`
        }
      }
    ]
  }))
  app.setState({
    taskTranscript: read,
    serverFeatures: [TRANSCRIPT_TAIL_FEATURE],
    sessions: { [SESSION]: parent }
  })
  const node = (revision: number) => (
    <StoreContext.Provider value={app}>
      <Transcript
        sessionId={SESSION}
        taskId={page.taskId}
        invocationId={invocationId}
        revision={revision}
      />
    </StoreContext.Provider>
  )
  const { container, render } = mount(node(0))
  await act(async () => {})
  expect(read.mock.calls).toEqual([[SESSION, page.taskId, "end"]])
  expect(container.textContent).toContain("51–52 of 52")
  expect(container.textContent).toContain("Latest saved message 52")
  expect(container.textContent).not.toContain("First saved message")
  await act(async () => button(container, "Load earlier").click())
  expect(read.mock.calls.at(-1)).toEqual([SESSION, page.taskId, 0])
  expect(container.textContent).toContain("First saved message")
  expect(container.textContent).toContain("Latest saved message 52")
  const first = container.querySelector("[data-transcript-row]")
  await act(async () => render(node(1)))
  await act(async () =>
    app.setState({
      taskTranscriptSaves: {
        unrelated: { [page.taskId]: { ...saved, messages: 53 } },
        [SESSION]: {
          other: { ...saved, taskId: "other", messages: 53 },
          [page.taskId]: { ...saved, invocationId: "old", messages: 53 }
        }
      }
    })
  )
  expect(read.mock.calls).toHaveLength(2)
  total = 53
  await act(async () =>
    app.setState({
      taskTranscriptSaves: { [SESSION]: { [page.taskId]: { ...saved, messages: total } } }
    })
  )
  expect(read.mock.calls).toHaveLength(3)
  expect(container.textContent).toContain("Latest saved message 53")
  expect(container.querySelector("[data-transcript-row]")).toBe(first)
  await act(async () =>
    app.setState({
      taskTranscriptSaves: { [SESSION]: { [page.taskId]: { ...saved, messages: total } } }
    })
  )
  expect(read.mock.calls).toHaveLength(3)
  invocationId = "replacement"
  await act(async () => render(node(2)))
  expect(read.mock.calls.at(-1)).toEqual([SESSION, page.taskId, "end"])
  expect(container.textContent).not.toContain("First saved message")
  expect(app.getState().sessions[SESSION]).toBe(parent)
})

test("switching invocation discards its outstanding transcript response", async () => {
  const app = store()
  const pending = Promise.withResolvers<typeof page>()
  const read = mock<AppState["taskTranscript"]>()
    .mockImplementationOnce(() => pending.promise)
    .mockResolvedValue({ ...page, invocationId: "replacement", updates: [] })
  app.setState({ taskTranscript: read, serverFeatures: [TRANSCRIPT_TAIL_FEATURE] })
  const node = (invocationId: string) => (
    <StoreContext.Provider value={app}>
      <Transcript
        sessionId={SESSION}
        taskId={page.taskId}
        invocationId={invocationId}
        revision={0}
      />
    </StoreContext.Provider>
  )
  const { container, render } = mount(node(page.invocationId))
  await act(async () => render(node("replacement")))
  expect(container.textContent).toContain("No saved messages yet.")
  await act(async () => pending.resolve(page))
  expect(container.textContent).not.toContain("Done.")
  expect(read.mock.calls).toEqual([
    [SESSION, page.taskId, "end"],
    [SESSION, page.taskId, "end"]
  ])
})

test("the R12 save notification reaches the viewer through ACP and the store", async () => {
  let source!: ReadableStreamDefaultController<AnyMessage>
  const requests: Record<string, unknown>[] = []
  let total = 2
  const stream = {
    readable: new ReadableStream<AnyMessage>({
      start: (controller) => {
        source = controller
      }
    }),
    writable: new WritableStream<AnyMessage>({
      write: (message) => {
        if (!("method" in message) || !("id" in message)) return
        let result: unknown = {}
        if (message.method === "initialize")
          result = {
            protocolVersion: PROTOCOL_VERSION,
            agentCapabilities: {
              _meta: { caudra: { features: [TRANSCRIPT_FEATURE, TRANSCRIPT_TAIL_FEATURE] } }
            }
          }
        else if (message.method === "session/new") result = { sessionId: SESSION }
        else if (message.method === "_caudra/task/transcript") {
          requests.push(message.params as Record<string, unknown>)
          result = { ...page, total }
        }
        source.enqueue({ jsonrpc: "2.0", id: message.id, result } as AnyMessage)
      }
    })
  }
  const app = store({
    fetch: async () => Response.json({ ticket: "local-test-ticket" }),
    openSocket: async () => ({
      stream,
      closed: new Promise(() => undefined),
      close: () => undefined
    })
  })
  await app.getState().newSession("/project")
  expect(app.getState().sessions[SESSION]?.readiness).toBe("ready")
  const { container } = mount(
    <StoreContext.Provider value={app}>
      <Transcript
        sessionId={SESSION}
        taskId={page.taskId}
        invocationId={page.invocationId}
        revision={0}
      />
    </StoreContext.Provider>
  )
  await act(async () => {})
  expect(requests).toEqual([{ sessionId: SESSION, taskId: page.taskId, from: "end" }])
  const notification = taskTranscriptSavedSchema.parse(fixture("task-transcript-saved"))
  total = 3
  await act(async () => {
    source.enqueue({
      jsonrpc: "2.0",
      method: "_caudra/event",
      params: {
        ...notification,
        sessionId: SESSION,
        event: { ...notification.event, messages: total }
      }
    } as AnyMessage)
  })
  expect(app.getState().taskTranscriptSaves[SESSION][page.taskId].messages).toBe(total)
  expect(requests).toHaveLength(2)
  expect(container.textContent).toContain("1–3 of 3")
  const revision = app.getState().orchestrationRevision[SESSION] ?? 0
  await act(async () => {
    source.enqueue({
      jsonrpc: "2.0",
      method: "_caudra/event",
      params: { ...notification, sessionId: SESSION }
    } as AnyMessage)
  })
  expect(requests).toHaveLength(2)
  expect(app.getState().taskTranscriptSaves[SESSION][page.taskId].messages).toBe(total)
  expect(app.getState().orchestrationRevision[SESSION] ?? 0).toBe(revision)
})

test.each([false, true])(
  "terminal state refreshes once, without a redundant read when opened terminal=%s",
  async (terminal) => {
    const app = store()
    const read = mock<AppState["taskTranscript"]>().mockResolvedValue(page)
    app.setState({ taskTranscript: read, serverFeatures: [TRANSCRIPT_TAIL_FEATURE] })
    const node = (ended: boolean, revision: number) => (
      <StoreContext.Provider value={app}>
        <Transcript
          sessionId={SESSION}
          taskId={page.taskId}
          invocationId={page.invocationId}
          terminal={ended}
          revision={revision}
        />
      </StoreContext.Provider>
    )
    const { render } = mount(node(terminal, 0))
    await act(async () => {})
    expect(read.mock.calls).toHaveLength(1)
    await act(async () => render(node(true, 1)))
    expect(read.mock.calls).toHaveLength(terminal ? 1 : 2)
    await act(async () => render(node(true, 2)))
    expect(read.mock.calls).toHaveLength(terminal ? 1 : 2)
    expect(read.mock.calls.every(([, , position]) => position === "end")).toBe(true)
  }
)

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

test("guidance its task gave back joins the draft after a blank line and says so", () => {
  const app = store()
  const { container } = mount(
    <StoreContext.Provider value={app}>
      <Guide sessionId={SESSION} task={task} disabled={false} refresh={() => undefined} />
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
      <Guide sessionId={SESSION} task={task} disabled={false} refresh={() => undefined} />
    </StoreContext.Provider>
  )

  expect(container.querySelector('[data-testid="task-guidance"]')?.textContent).toBe(`${HALF_WRITTEN}${FROM_AGENT_TEXT}`)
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
      <Guide sessionId={SESSION} task={task} disabled={false} refresh={() => undefined} />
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
