import { expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { emptySession } from "@/chat/reducer"
import type { OpenTarget } from "@/chat/machine/messages"
import type { ChatTarget } from "@/chat/reveal"
import type { ChatSession } from "@/chat/types"
import type { RunningShell, SessionStatus } from "@/events/stream"
import { nodeIdSchema } from "@/lib/node"
import { appRouter } from "#web/router"
import type { ListedSession } from "@/sessions/api"
import { ATTENTION_LABELS, planProgress } from "@/sessions/organization"
import { CARD_SUBAGENTS, FIRST_PROMPT, LAST_PROMPT, RailCard } from "#web/sessions/rail-card"
import { moreSubagents, shellsLabel, STOPPING } from "#web/status/session-status"
import { createAppStore, OFFLINE, StoreContext, type AppStore } from "@/store"

const APP = "/work/app"
const SESSION: ListedSession = { id: "s1", cwd: APP, title: null, name: "fix the build" }
const LISTED = CARD_SUBAGENTS + 1
const UNLISTED = 2
const SHELLS = 2
const NODE = nodeIdSchema.parse("r".repeat(43))
const SUBAGENTS = '[data-testid="card-subagents"]'
const SHELL_LINE = 'data-testid="card-shells"'
const PLAN_LINE = 'data-testid="card-plan"'
const CONTEXT_LINE = 'data-testid="card-context"'

globalThis.IS_REACT_ACT_ENVIRONMENT = true

function store(status: SessionStatus, loaded: boolean): AppStore {
  const app = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const chat: ChatSession = {
    ...emptySession(SESSION.id, APP),
    plan: [
      { content: "read", priority: "medium", status: "completed" },
      { content: "edit", priority: "medium", status: "in_progress" },
      { content: "test", priority: "medium", status: "pending" },
    ],
    usage: { used: 50_000, size: 200_000 },
  }
  app.setState({ statuses: { [SESSION.id]: status }, sessions: loaded ? { [SESSION.id]: chat } : {} })
  app.getInitialState = app.getState
  return app
}

function card(app: AppStore): HTMLElement {
  const container = document.createElement("div")
  container.innerHTML = renderToStaticMarkup(
    <StoreContext.Provider value={app}>
      <RailCard session={SESSION} pill="working" onReveal={() => undefined} />
    </StoreContext.Provider>
  )
  return container
}

test("a loaded session's card names its first subagents, counts the rest and its shells, and tells its plan and context", () => {
  const status: SessionStatus = {
    session: SESSION.id,
    state: "working",
    holder: "server",
    subagents: Array.from({ length: LISTED }, (_, index) => ({ id: `t${index}`, name: `subagent ${index}`, started_at_ms: 0 })),
    more: UNLISTED,
    shells: SHELLS,
    stopping: true,
  }

  const shown = card(store(status, true))
  const subagents = shown.querySelector(SUBAGENTS)!

  expect(shown.querySelector('[data-testid="card-status"]')?.textContent).toBe(STOPPING)
  expect(shown.textContent).not.toContain(ATTENTION_LABELS.working)
  expect([...subagents.querySelectorAll("button")].map((button) => button.textContent)).toEqual(
    Array.from({ length: CARD_SUBAGENTS }, (_, index) => `subagent ${index}`)
  )
  expect(subagents.textContent).toContain(moreSubagents(LISTED - CARD_SUBAGENTS + UNLISTED))
  expect(shown.querySelector(`[${SHELL_LINE}] button`)?.textContent).toBe(shellsLabel(SHELLS))
  expect(shown.querySelector('[data-testid="card-plan-progress"]')?.textContent).toBe(planProgress(1, 3))
  expect([...shown.querySelectorAll(".plan-lineage-step")].map((step) => step.getAttribute("data-status"))).toEqual(["completed", "in_progress", "pending"])
  expect(shown.innerHTML).toContain(CONTEXT_LINE)
})

test("a session the page has not loaded, whose node went offline, says so and leaves out what it does not know", () => {
  const status: SessionStatus = {
    session: SESSION.id,
    node: NODE,
    state: "working",
    holder: "server",
    subagents: [],
    more: 0,
    held_by: { node: NODE, instance: "i1", kind: "headless", pid: 1 },
    offline: true,
  }

  const shown = card(store(status, false))

  expect(shown.textContent).toContain(OFFLINE)
  expect(shown.querySelector(SUBAGENTS)).toBeNull()
  for (const line of [SHELL_LINE, PLAN_LINE, CONTEXT_LINE]) {
    expect(shown.innerHTML).not.toContain(line)
  }
  expect(shown.textContent).not.toContain(STOPPING)
})

const IDLE: SessionStatus = { session: SESSION.id, state: "idle", holder: "server", subagents: [], more: 0 }
const FIRST_LINE = '[data-testid="card-first-prompt"]'
const LAST_LINE = '[data-testid="card-last-prompt"]'
const MODEL_LINE = '[data-testid="card-model"]'

test.each<[string, Partial<ListedSession>, string | null, string | null, string | null]>([
  [
    "both prompts and the model",
    { firstPrompt: "fix the build", lastPrompt: "now the tests", model: "anthropic/claude-opus-5-5" },
    "fix the build",
    "now the tests",
    "claude-opus-5-5",
  ],
  ["one prompt when the last is the first", { firstPrompt: "fix the build", lastPrompt: " fix the build " }, null, "fix the build", null],
  ["no prompt or model it does not know", {}, null, null, null],
])("a card shows %s", (_case, fields, first, last, model) => {
  const container = document.createElement("div")
  container.innerHTML = renderToStaticMarkup(
    <StoreContext.Provider value={store(IDLE, false)}>
      <RailCard session={{ ...SESSION, ...fields }} pill={null} onReveal={() => undefined} />
    </StoreContext.Provider>
  )
  const text = (selector: string) => container.querySelector(selector)?.lastChild?.textContent ?? null

  expect(container.querySelector(FIRST_LINE)?.textContent ?? null).toBe(first && `${FIRST_PROMPT}: ${first}`)
  expect(container.querySelector(LAST_LINE)?.textContent ?? null).toBe(last && `${LAST_PROMPT}: ${last}`)
  expect(text(MODEL_LINE)).toBe(model)
})

test.each([
  [1, 1, "1 of 1 step"],
  [2, 7, "2 of 7 steps"],
])("%d done of %d reads as %p", (done, total, label) => {
  expect(planProgress(done, total)).toBe(label)
})

const SHELL_CALL = "call-shell"
const SHELL_TASK = "task-shell"
const HOME = "/"

test.each<[string, RunningShell, string, Record<string, string>]>([
  ["a background command shows its task in the Tasks panel too", { call_id: SHELL_CALL, task: SHELL_TASK }, `/sessions/${SESSION.id}`, { panel: "tasks", task: SHELL_TASK }],
  ["a command in the turn leaves the page where it was", { call_id: SHELL_CALL }, HOME, {}],
])("%s", async (_case, newest, pathname, search) => {
  const app = store({ ...IDLE, shells: 2, running_shells: [{ call_id: "older" }, newest] }, false)
  const revealInChat = mock((_session: OpenTarget, _target: ChatTarget) => undefined)
  app.setState({ revealInChat })
  const router = appRouter(createMemoryHistory({ initialEntries: [HOME] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  act(() =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={app}>
          <RailCard session={SESSION} pill={null} onReveal={() => undefined} />
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )

  act(() => container.querySelector<HTMLElement>(`[${SHELL_LINE}] button`)!.click())
  await act(() => router.load())
  act(() => root.unmount())
  container.remove()

  expect(revealInChat.mock.calls).toEqual([[SESSION, { kind: "shell", shell: newest }]])
  expect([router.state.location.pathname, router.state.location.search]).toEqual([pathname, search])
})
