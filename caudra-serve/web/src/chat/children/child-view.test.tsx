import { afterEach, describe, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { BTW_TASKS_FEATURE, TASK_QUEUE_FEATURE } from "@/acp/controls"
import { applyPage, applyReadFailed, newConversation, startRead, type ChildConversation, type PageRead } from "@/chat/children/reconcile"
import { emptySession, reduce } from "@/chat/reducer"
import type { ChatSession, Subagent } from "@/chat/types"
import { joinedDrafts } from "@/composer/draft"
import { LIST_FEATURE, REPLACE, REPLACE_CURRENT, SEND_GUIDANCE, TRANSCRIPT_FEATURE, TRANSCRIPT_TAIL_FEATURE, type Task, type TranscriptPage } from "@/orchestration/model"
import { createAppStore, NO_CONTROLS, StoreContext, type AppStore } from "@/store"

import { AncestorSteps, ChildComposer, ChildView, escapeCloses, sheetKeepsEscape, type ChildMode } from "./child-view"
import { ParentContext } from "./source"
import { UnreadGuidance } from "./unread-guidance"
import { MOVE_TO_COMPOSER, STOP_CHILD, STOP_FAILED, TASK_CONTROLS, TRY_AGAIN, UNREAD_GUIDANCE } from "@/chat/children/words"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PARENT = "parent"
const GUIDANCE = "Look in src/chat first."
const REFUSED = "The subagent already finished."
const HALF_WRITTEN = "Then ask about"
const UNREAD = '[data-testid="unread-guidance"]'
const CHILD: Subagent = { id: "tsk_find-the-callers", label: "Find the callers", state: "working", tokens: null, activity: null, error: null, childSessionId: `${PARENT}/tsk_find-the-callers` }

type Guided = [sessionId: string, taskId: string, text: string, interrupt: boolean]

const mounted: Root[] = []
afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function storeWith(stopped: () => Promise<void>, guided: () => Promise<{ guidance: "queued" | "interrupted" }>, features: string[]) {
  const store: AppStore = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
  })
  const stops: string[][] = []
  const guides: Guided[] = []
  store.setState({
    sessionControls: { [PARENT]: { ...NO_CONTROLS, features } },
    stopChild: (...args: string[]) => {
      stops.push(args)
      return stopped()
    },
    guideTask: (...args: Guided) => {
      guides.push(args)
      return guided()
    },
  } as never)
  return { store, stops, guides }
}

function composer(stopped: () => Promise<void>, guided: () => Promise<{ guidance: "queued" | "interrupted" }> = () => Promise.reject(new Error(REFUSED)), features: string[] = []) {
  const { store, stops, guides } = storeWith(stopped, guided, features)
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <StoreContext value={store}>
        <ChildComposer sessionId={PARENT} subagent={CHILD} ready />
      </StoreContext>,
    ),
  )
  const button = (name: string) => [...container.querySelectorAll<HTMLButtonElement>("button")].find((found) => found.textContent === name)!
  const field = container.querySelector("textarea")!
  const type = (text: string) =>
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field, text)
      field.dispatchEvent(new Event("input", { bubbles: true }))
    })
  const alert = () => container.querySelector('[role="alert"]')?.textContent ?? null
  const controls = () => container.querySelector("summary")?.textContent ?? null
  return { button, field, type, alert, controls, stops, guides }
}

/** A chat pane with a parent lane and a child's conversation, each holding a button and a field. */
function pane() {
  const chat = document.createElement("div")
  chat.dataset.testid = "chat"
  chat.innerHTML = `<div data-lane><button></button><textarea></textarea></div><section><button></button><textarea></textarea><div role="menu"><button></button></div></section>`
  document.body.append(chat)
  const [lane, view] = [chat.querySelector<HTMLElement>("[data-lane]")!, chat.querySelector("section")!]
  return { lane, view }
}

function drafted(field: HTMLTextAreaElement): HTMLTextAreaElement {
  field.value = GUIDANCE
  return field
}

type Place = "body" | "parent button" | "child button" | "child menu" | "empty child field" | "child draft" | "parent draft"

function placeOf(place: Place, { lane, view }: ReturnType<typeof pane>): Element {
  switch (place) {
    case "body":
      return document.body
    case "parent button":
      return lane.querySelector("button")!
    case "child button":
      return view.querySelector("button")!
    case "child menu":
      return view.querySelector('[role="menu"] button')!
    case "empty child field":
      return view.querySelector("textarea")!
    case "child draft":
      return drafted(view.querySelector("textarea")!)
    case "parent draft":
      return drafted(lane.querySelector("textarea")!)
  }
}

describe("a child's composer", () => {
  test("stops the child on its parent's session, and a refused stop says so and sends nothing else", async () => {
    const { button, alert, stops, guides } = composer(() => Promise.reject(new Error(REFUSED)))

    await act(async () => button(STOP_CHILD).click())

    expect(stops).toEqual([[PARENT, CHILD.id, "subagent"]])
    expect(alert()).toBe(REFUSED)
    expect(guides).toEqual([])
    expect(button(STOP_CHILD).disabled).toBe(false)
  })

  test("a stop refused without a reason still says it failed", async () => {
    const { button, alert } = composer(() => Promise.reject("gone"))

    await act(async () => button(STOP_CHILD).click())

    expect(alert()).toBe(STOP_FAILED)
  })

  test("refused guidance keeps its text and is sent once, as asked", async () => {
    const { button, field, type, alert, guides } = composer(() => Promise.resolve())
    type(GUIDANCE)

    await act(async () => button(SEND_GUIDANCE).click())

    expect(guides).toEqual([[PARENT, CHILD.id, GUIDANCE, false]])
    expect(alert()).toBe(REFUSED)
    expect(field.value).toBe(GUIDANCE)
  })

  test("a refused replacement never falls back to queued guidance", async () => {
    const { button, type, alert, guides } = composer(() => Promise.resolve())
    type(GUIDANCE)

    act(() => button(REPLACE).click())
    await act(async () => button(REPLACE_CURRENT).click())

    expect(guides).toEqual([[PARENT, CHILD.id, GUIDANCE, true]])
    expect(alert()).toBe(REFUSED)
  })

  test.each<[string, string[], string | null]>([
    ["none of their features", [], null],
    ["one of their features", [BTW_TASKS_FEATURE], TASK_CONTROLS],
  ])("a session with %s shows more controls only then", (_name, features, summary) => {
    expect(composer(() => Promise.resolve(), undefined, features).controls()).toBe(summary)
  })
})

describe("guidance a child ended without reading", () => {
  /** The foot of a child's conversation, as the view lays it out: the bar for
   * guidance given back, and the composer while the child works. */
  function foot(store: AppStore, subagent: Subagent) {
    return (
      <StoreContext value={store}>
        <UnreadGuidance sessionId={PARENT} taskId={subagent.id} />
        {subagent.state === "working" && <ChildComposer sessionId={PARENT} subagent={subagent} ready />}
      </StoreContext>
    )
  }

  function mount(store: AppStore, subagent: Subagent) {
    const container = document.createElement("div")
    document.body.append(container)
    const root = createRoot(container)
    mounted.push(root)
    act(() => root.render(foot(store, subagent)))
    return { container, render: (next: Subagent) => act(() => root.render(foot(store, next))) }
  }

  const unread = (container: HTMLElement) => container.querySelector(UNREAD)?.textContent ?? null

  test.each([false, true])("moves to the main draft even if it is stashed (editing: %s)", (editing) => {
    const { store } = storeWith(() => Promise.resolve(), () => Promise.resolve({ guidance: "queued" }), [TASK_QUEUE_FEATURE])
    store.getState().setDraft(PARENT, { text: HALF_WRITTEN, attachments: [] })
    if (editing) {
      store.getState().patchControls(PARENT, { queueEdit: { id: 1, messageId: null, stash: store.getState().drafts[PARENT] } })
      store.getState().setDraft(PARENT, { text: CHILD.label, attachments: [] })
    }
    store.getState().receiveTaskQueue({ sessionId: PARENT, taskId: CHILD.id, revision: 1, delivery: "separate", items: [], ended: true, withdrawn: [{ id: "g1", text: GUIDANCE }] })
    const { container } = mount(store, { ...CHILD, state: "stopped" })
    const shown = container.textContent

    act(() => [...container.querySelectorAll("button")].find((found) => found.textContent === MOVE_TO_COMPOSER)!.click())

    expect(shown).toBe(`${UNREAD_GUIDANCE}${GUIDANCE}${MOVE_TO_COMPOSER}`)
    if (editing) {
      expect(store.getState().drafts[PARENT].text).toBe(CHILD.label)
      act(() => store.getState().cancelQueueEdit(PARENT))
    }
    expect(store.getState().drafts[PARENT]).toEqual(joinedDrafts({ text: HALF_WRITTEN, attachments: [] }, { text: GUIDANCE, attachments: [] }))
    expect(container.textContent).toBe("")
  })

  test("given back while the composer still shows, it stays once the child stops", () => {
    const { store } = storeWith(() => Promise.resolve(), () => Promise.resolve({ guidance: "queued" }), [TASK_QUEUE_FEATURE])
    store.getState().receiveTaskQueues(PARENT, [{ taskId: CHILD.id, revision: 1, delivery: "separate", items: [{ id: "g1", text: GUIDANCE, editing: false, lane: "steer", fromAgent: false }] }])
    const { container, render } = mount(store, CHILD)

    act(() => store.getState().receiveTaskQueue({ sessionId: PARENT, taskId: CHILD.id, revision: 2, delivery: "separate", items: [], ended: true, withdrawn: [{ id: "g1", text: GUIDANCE }] }))
    const whileWorking = { field: container.querySelector("textarea")!.value, unread: unread(container) }
    render({ ...CHILD, state: "stopped" })

    expect(whileWorking).toEqual({ field: "", unread: `${UNREAD_GUIDANCE}${GUIDANCE}${MOVE_TO_COMPOSER}` })
    expect(container.querySelector("textarea")).toBeNull()
    expect(unread(container)).toBe(`${UNREAD_GUIDANCE}${GUIDANCE}${MOVE_TO_COMPOSER}`)
  })

  test("given back while the child still reads guidance, it goes to the child's own message box", () => {
    const { store } = storeWith(() => Promise.resolve(), () => Promise.resolve({ guidance: "queued" }), [TASK_QUEUE_FEATURE])
    const { container } = mount(store, CHILD)

    act(() => store.getState().returnGuidance(PARENT, CHILD.id, [{ id: "g1", text: GUIDANCE, edited: true }]))

    expect(container.querySelector("textarea")!.value).toBe(GUIDANCE)
    expect(unread(container)).toBeNull()
  })
})

describe("Escape in a child's conversation", () => {
  test.each<[Exclude<ChildMode, "sheet">, Place, boolean]>([
    ["split", "child button", true],
    ["split", "empty child field", true],
    ["split", "body", false],
    ["split", "parent button", false],
    ["split", "child menu", false],
    ["split", "child draft", false],
    ["inplace", "body", true],
    ["inplace", "child button", true],
    ["inplace", "child menu", false],
    ["inplace", "child draft", false],
    ["inplace", "parent draft", false],
  ])("shown %s, from the %s, closes it: %p", (mode, place, closes) => {
    const shown = pane()

    expect(escapeCloses(placeOf(place, shown), shown.view, mode)).toBe(closes)
  })

  test.each<[Place, boolean]>([
    ["child button", false],
    ["empty child field", false],
    ["child menu", true],
    ["child draft", true],
  ])("the sheet, from the %s, stays open: %p", (place, keeps) => {
    expect(sheetKeepsEscape(placeOf(place, pane()))).toBe(keeps)
  })
})

describe("the way back up from a nested child", () => {
  const NESTED: Subagent = { ...CHILD, id: "read-the-tests", label: "Read the tests", childSessionId: `${PARENT}/read-the-tests`, parentSessionId: CHILD.childSessionId }

  function steps(subagentId: string) {
    const { store } = storeWith(() => Promise.resolve(), () => Promise.resolve({ guidance: "queued" }), [])
    const session = { ...emptySession(PARENT, null), subagents: [CHILD, NESTED] }
    const container = document.createElement("div")
    document.body.append(container)
    const root = createRoot(container)
    mounted.push(root)
    act(() =>
      root.render(
        <StoreContext value={store}>
          <ParentContext value={{ sessionId: PARENT, subscribe: () => () => undefined, get: () => session }}>
            <AncestorSteps sessionId={PARENT} subagentId={subagentId} />
          </ParentContext>
        </StoreContext>,
      ),
    )
    return { store, buttons: [...container.querySelectorAll("button")] }
  }

  test("a child the root started has no steps above it", () => {
    expect(steps(CHILD.id).buttons).toEqual([])
  })

  test("a nested child names the child that started it, which opens its conversation", () => {
    const { store, buttons } = steps(NESTED.id)

    expect(buttons.map((button) => button.textContent)).toEqual([CHILD.label])
    act(() => buttons[0].click())
    expect(store.getState().openChildren[PARENT]).toBe(CHILD.id)
  })
})

describe("a conversation read from saved pages", () => {
  const TASK: Task = { kind: "agent", owner: null, task_id: "tsk_find-the-callers", invocation_id: "inv_1", call_id: "call-1", root_call_id: "call-1", label: CHILD.label, state: "succeeded", background: true, mode: "build", generation: 1, created_at: 1, updated_at: 2, result_truncated: false, reports_truncated: false }
  const SAVED_REPLY = "Every caller is in src/chat."

  function page(start: number): TranscriptPage {
    return {
      taskId: TASK.task_id,
      invocationId: TASK.invocation_id,
      updates: [{ sessionUpdate: "agent_message_chunk", messageId: "reply", content: { type: "text", text: SAVED_REPLY }, _meta: { caudra: { messageIndex: start } } }],
      nextCursor: null,
      prevCursor: start === 0 ? null : start - 50,
      total: start + 1,
      snapshotId: "snapshot-1",
      snapshotChanged: false,
      stableIds: true,
      start,
      end: start + 1,
      saved: [],
      settled: [],
      finished: true,
      dropped: false,
    }
  }

  function saved(start: number): ChildConversation {
    const read: PageRead = { position: "end", have: [] }
    return applyPage(startRead(newConversation(TASK.task_id, null, null, true), read), read, page(start))
  }

  function view(conversation: ChildConversation | undefined, session: Partial<ChatSession> = {}) {
    const { store } = storeWith(() => Promise.resolve(), () => Promise.resolve({ guidance: "queued" }), [LIST_FEATURE, TRANSCRIPT_FEATURE, TRANSCRIPT_TAIL_FEATURE])
    const reads: string[][] = []
    store.setState({
      sessions: { [PARENT]: { ...emptySession(PARENT, null), readiness: "ready", childConversations: conversation === undefined ? {} : { [TASK.task_id]: conversation }, ...session } },
      listTasks: async () => ({ tasks: [TASK], workflows: [] }),
      readEarlier: (...args: string[]) => void reads.push(args),
    } as never)
    const container = document.createElement("div")
    document.body.append(container)
    const root = createRoot(container)
    mounted.push(root)
    act(() =>
      root.render(
        <StoreContext value={store}>
          <ParentContext value={{ sessionId: PARENT, subscribe: store.subscribe, get: () => store.getState().sessions[PARENT] }}>
            <ChildView sessionId={PARENT} subagentId={TASK.task_id} mode="split" ready />
          </ParentContext>
        </StoreContext>,
      ),
    )
    const shown = () => container.querySelector('[data-testid="child-shown"]')?.getAttribute("data-shown") ?? null
    return { container, reads, shown }
  }

  test("a task the session holds no row of stands on its listed row, and reads its earlier page at the list's top", async () => {
    const { container, reads } = view(saved(50))
    await act(async () => undefined)
    const asked = reads.length

    act(() => container.querySelector<HTMLButtonElement>('[data-testid="load-earlier"]')!.click())

    expect(container.querySelector("h2")?.textContent).toBe(TASK.label)
    expect(container.querySelector('[data-testid="message-list"]')?.textContent).toContain(SAVED_REPLY)
    expect(container.querySelector('[data-testid="child-composer"]')).toBeNull()
    expect(reads.slice(asked)).toEqual([[PARENT, TASK.task_id]])
  })

  test.each<[string, () => ChildConversation | undefined, string | null]>([
    ["a read under way", () => startRead(newConversation(TASK.task_id, null, null, true), { position: "end", have: [] }), "loading"],
    ["a failed read", () => applyReadFailed(startRead(newConversation(TASK.task_id, null, null, true), { position: "end", have: [] })), "failed"],
    ["no conversation", () => undefined, "unavailable"],
  ])("%s says so in place of the rows", async (_name, conversation, expected) => {
    const { shown } = view(conversation())
    await act(async () => undefined)

    expect(shown()).toBe(expected)
  })

  test("a failed read offers to try again", async () => {
    const { container, reads } = view(applyReadFailed(startRead(newConversation(TASK.task_id, null, null, true), { position: "end", have: [] })))

    act(() => [...container.querySelectorAll("button")].find((button) => button.textContent === TRY_AGAIN)!.click())

    expect(reads).toEqual([[PARENT, TASK.task_id]])
  })

  test("a child whose conversation this page cannot read shows the calls its parent was told of", async () => {
    const parent = reduce({ ...emptySession(PARENT, null), readiness: "ready" }, [
      { type: "update", update: { sessionUpdate: "tool_call", toolCallId: "read-callers", title: "Read callers", status: "completed", _meta: { caudra: { toolName: "file_read" } } } },
    ])
    const { container, shown } = view(undefined, { entities: parent.entities, children: { [TASK.task_id]: ["tool:read-callers"] }, childTier: "vendor" })
    await act(async () => undefined)

    expect(shown()).toBeNull()
    expect(container.querySelector('[data-testid="message-list"] [data-row-key]')).not.toBeNull()
  })
})
