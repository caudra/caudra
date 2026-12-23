import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { afterEach, describe, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, memo, Profiler, type ComponentProps, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { shownList } from "#web/test/plain-list"
import * as composerModule from "#web/composer/composer"
import { newConversation } from "@/chat/children/reconcile"
import { NO_PREFILL, type Prefill } from "@/chat/prefill"
import { emptySession, reduce } from "@/chat/reducer"
import type { Ask, ChatSession, Subagent } from "@/chat/types"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { SESSION_MENU } from "#web/lib/menu-labels"
import * as guideModule from "#web/orchestration/guide"
import { LIST_FEATURE } from "@/orchestration/model"
import { appRouter } from "#web/router"
import { AWAITING_APPROVAL } from "@/status/activity"
import * as prefillModule from "#web/status/prefill"
import { prefillText } from "@/status/prefill-words"
import { createAppStore, StoreContext, type AppState, type AppStore } from "@/store"

const SESSION = "s1"
const TOTAL = 48_000
const CACHED = 8_000
const BAR = '[data-testid="prefill-bar"]'
const PROMPT = '[data-testid="prompt"]'
const CARD = '[data-testid="delegation-card"]'
const CHILD_BAR = '[data-testid="child-prefill"] [data-testid="prefill-bar"]'
const CHILD = "child-1"
const DELEGATING_CALL = "delegate"
const DELEGATING_TOOL = "task"
const CHILD_ROW: Subagent = { id: CHILD, label: "Map the callees", state: "working", tokens: null, activity: null, error: null, childSessionId: `${SESSION}/${CHILD}`, parentToolCallId: DELEGATING_CALL }
const DELEGATING: SessionUpdate = { sessionUpdate: "tool_call", toolCallId: DELEGATING_CALL, title: DELEGATING_TOOL, status: "in_progress", rawInput: {}, _meta: { caudra: { toolName: DELEGATING_TOOL } } }
const ELSEWHERE = `[data-testid="chat"] button[aria-label="${SESSION_MENU}"]`
const ACTIVITY = '[data-testid="status-activity"]'
const REPLY = "Streaming"
const REPLY_CHUNK: SessionUpdate = { sessionUpdate: "agent_message_chunk", content: { type: "text", text: REPLY } }
const PERMISSION: Ask = { kind: "permission", requestId: 1, toolCall: { toolCallId: "c1" }, options: [] }
const RealComposer = composerModule.Composer
const RealGuide = guideModule.Guide
const RealMeter = prefillModule.PrefillMeter
const renders = { composer: 0, guide: 0, meter: 0 }
void mock.module("#web/composer/composer", () => ({
  ...composerModule,
  Composer: memo((props: ComponentProps<typeof RealComposer>) => {
    renders.composer++
    return <RealComposer {...props} />
  }),
}))
void mock.module("#web/orchestration/guide", () => ({
  ...guideModule,
  Guide: (props: ComponentProps<typeof RealGuide>) => {
    renders.guide++
    return <RealGuide {...props} />
  },
}))
void mock.module("#web/status/prefill", () => ({
  ...prefillModule,
  PrefillMeter: (props: ComponentProps<typeof RealMeter>) => {
    renders.meter++
    return <RealMeter {...props} />
  },
}))
const { ChatPane } = await import("#web/chat/chat-pane")
const { default: OrchestrationPanel } = await import("#web/orchestration/panel")

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const reading = (processed: number): Prefill => ({ progress: { processed, total: TOTAL, cache: CACHED }, rate: NO_PREFILL.rate, answered: false, stopping: false, wait: null })

function storeWith(session: ChatSession, state: Partial<AppState> = {}): AppStore {
  const store = createAppStore({
    fetch: async () => Response.json({}),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ chatConnection: "open", sessions: { [SESSION]: session }, activeSessionId: SESSION, ...state })
  return store
}

function mount(node: ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(node))
  return container
}

const ready = (): ChatSession => ({ ...emptySession(SESSION, "/proj"), readiness: "ready" })

function paneOf(prefill: Prefill, session: ChatSession = ready(), state: Partial<AppState> = {}): { store: AppStore; container: HTMLElement; session: () => ChatSession } {
  const store = storeWith({ ...session, prefill }, state)
  const container = mount(
    <StoreContext value={store}>
      <ChatPane sessionId={SESSION} />
    </StoreContext>
  )
  return { store, container, session: () => store.getState().sessions[SESSION]! }
}

/** A session whose delegating call's child is working, with its conversation open. */
function delegating(): ChatSession {
  const session = reduce(ready(), [{ type: "update", update: DELEGATING }])
  return {
    ...session,
    subagents: [CHILD_ROW],
    delegations: { [DELEGATING_CALL]: CHILD },
    childConversations: { [CHILD]: newConversation(CHILD, CHILD_ROW.childSessionId!, DELEGATING_CALL, false) },
  }
}

const counted = () => ({ ...renders, lists: shownList.renders, rows: { ...shownList.commits } })

function changed(store: AppStore, session: ChatSession) {
  act(() => store.setState({ sessions: { [SESSION]: session } }))
}

describe("a progress frame", () => {
  test("draws the meter again and never the composer or the message list", () => {
    const { store, container, session } = paneOf(reading(CACHED))
    const before = counted()

    changed(store, { ...session(), prefill: reading(TOTAL / 2) })

    expect(container.querySelector(BAR)?.getAttribute("aria-valuenow")).toBe("50")
    expect(counted()).toEqual({ ...before, meter: before.meter + 1 })
    changed(store, { ...session(), title: "Renamed" })
    expect(renders.composer).toBeGreaterThan(before.composer)
  })

  test("of a streaming reply updates the text without redrawing the list or composer", () => {
    const { store, container, session } = paneOf(NO_PREFILL, reduce(ready(), [{ type: "update", update: REPLY_CHUNK }]))
    const before = counted()

    changed(store, reduce(session(), [{ type: "update", update: REPLY_CHUNK }]))

    expect(container.textContent).toContain(`${REPLY}${REPLY}`)
    expect(counted().composer).toBe(before.composer)
    expect(counted().lists).toBe(before.lists)
  })

  test("of a child draws the child's meter again and nothing else of either conversation", () => {
    const { store, session } = paneOf(NO_PREFILL, delegating(), { sideViews: { [SESSION]: { kind: "child", key: CHILD } } })
    changed(store, { ...session(), childPrefill: { [CHILD]: reading(CACHED) } })
    const before = counted()

    changed(store, { ...session(), childPrefill: { [CHILD]: reading(TOTAL / 2) } })

    expect(document.querySelector(CHILD_BAR)?.getAttribute("aria-valuenow")).toBe("50")
    expect(before.guide).toBeGreaterThan(0)
    expect(document.querySelector(CARD) !== null && Object.hasOwn(before.rows, `tool:${DELEGATING_CALL}`)).toBe(true)
    expect(counted()).toEqual({ ...before, meter: before.meter + 1 })
  })

  test("never draws an open Tasks panel again", async () => {
    const store = storeWith({ ...ready(), prefill: reading(CACHED) }, { sessionControls: { [SESSION]: { features: [LIST_FEATURE] } }, listTasks: () => new Promise(() => undefined) } as never)
    const router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}`] }))
    await router.load()
    let commits = 0
    mount(
      <RouterContextProvider router={router}>
        <StoreContext value={store}>
          <SidebarProvider>
            <Profiler id="tasks" onRender={() => commits++}>
              <OrchestrationPanel />
            </Profiler>
          </SidebarProvider>
        </StoreContext>
      </RouterContextProvider>
    )
    const before = commits
    const session = () => store.getState().sessions[SESSION]!

    changed(store, { ...session(), prefill: reading(TOTAL / 2), childPrefill: { [CHILD]: reading(CACHED) } })

    expect(commits).toBe(before)
    changed(store, { ...session(), subagents: [CHILD_ROW] })
    expect(commits).toBeGreaterThan(before)
  })

  test("changes what a screen reader hears only when the whole percent changes", () => {
    expect(prefillText({ processed: 24_000, total: TOTAL, cache: CACHED })).toBe(prefillText({ processed: 24_400, total: TOTAL, cache: CACHED }))
    expect(prefillText({ processed: 24_000, total: TOTAL, cache: CACHED })).not.toBe(prefillText({ processed: 24_480, total: TOTAL, cache: CACHED }))
  })
})

describe("the strip", () => {
  test.each<[string, Ask[], string | null]>([
    ["shows the bar while the turn reads its prompt", [], null],
    ["names an approval the turn waits on instead", [PERMISSION], AWAITING_APPROVAL],
  ])("%s", (_name, asks, text) => {
    const { store, container, session } = paneOf(reading(CACHED))
    changed(store, { ...session(), turn: { promptId: "p" }, asks })

    expect(container.querySelector(BAR) === null).toBe(text !== null)
    if (text !== null) expect(container.querySelector(ACTIVITY)?.textContent).toBe(text)
  })
})

describe("focus on the bar", () => {
  test("moves to the prompt field when the bar goes", () => {
    const { store, container, session } = paneOf(reading(CACHED))
    act(() => container.querySelector<HTMLElement>(BAR)!.focus())

    changed(store, { ...session(), prefill: NO_PREFILL })

    expect(document.activeElement === container.querySelector(PROMPT)).toBe(true)
  })

  test("stays where it is when it was elsewhere as the bar goes", () => {
    const { store, container, session } = paneOf(reading(CACHED))
    const elsewhere = container.querySelector<HTMLElement>(ELSEWHERE)!
    act(() => elsewhere.focus())

    changed(store, { ...session(), prefill: NO_PREFILL })

    expect(document.activeElement === elsewhere).toBe(true)
  })
})
