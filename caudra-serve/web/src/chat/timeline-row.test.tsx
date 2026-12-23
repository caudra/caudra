import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { AskedQuestion } from "@/acp/controls"
import type { RefusedAccount } from "@/acp/meta"
import type { OutputPage } from "@/acp/structured"
import type { TaskReport } from "@/acp/tasks"
import { CHILD_DETAILS } from "@/chat/children/words"
import type { TimelineRow } from "@/chat/timeline"
import { ASK_KINDS, EVENT_DETAILS, SECRET_ASK, TimelineItem } from "#web/chat/timeline-row"
import { STATE_LABELS } from "@/chat/tools/model"
import { ServicesContext, TranscriptContext, type ChatServices } from "@/chat/transcript"
import type { Ask, ChatItem } from "@/chat/types"
import { emptySession } from "@/chat/reducer"
import { loginChoicesPath } from "@/hub-provider-accounts/api"
import { OPEN_PROVIDERS, SIGN_IN_AGAIN, signInAgainTitle } from "@/hub-provider-accounts/text"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { appRouter } from "#web/router"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { OPEN_IN_TASKS } from "#web/orchestration/task-link"
import { createAppStore, StoreContext } from "@/store"
import { sourceOf } from "@/test/transcript"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const EVENT_KEY = "event:1"
const EVENT_ID = "e1"
const HANDLE = "event-output"
const PREVIEW = '{"kind":"note"}'
const TASK_KEY = "task:job"
const TASK_ID = "job"
const COMMAND = "npm run build"
const LAST_LINE = "built 3 files"
const ASK_KEY = "ask:1"

let root: Root | null = null

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.replaceChildren()
})

test("an event too large to send loads its details only once the row is opened", async () => {
  const asked: string[] = []
  const outputPage = (_id: string, handle: string): Promise<OutputPage> => {
    asked.push(handle)
    return Promise.resolve({ handle, bytes: PREVIEW.length, offset: 0, nextOffset: null, text: PREVIEW })
  }
  const item: ChatItem = {
    type: "deferred-event",
    key: EVENT_KEY,
    notification: { sessionId: "s", runId: null, eventId: EVENT_ID, event: { deferred: true, bytes: PREVIEW.length, handle: HANDLE } },
  }
  const row: TimelineRow = { kind: "deferred-event", id: EVENT_KEY, key: EVENT_KEY, turn: "", size: "", footer: null }
  const host = document.body.appendChild(document.createElement("div"))
  root = createRoot(host)
  act(() =>
    root!.render(
      <ServicesContext value={{ outputPage }}>
        <TranscriptContext value={sourceOf([item])}>
          <TimelineItem row={row} />
        </TranscriptContext>
      </ServicesContext>
    )
  )
  const details = host.querySelector("details")!
  const closed = [details.querySelector("summary")?.textContent, [...asked], host.querySelectorAll("button").length]

  await act(async () => {
    details.open = true
    details.dispatchEvent(new Event("toggle"))
  })

  expect(closed).toEqual([EVENT_DETAILS, [], 0])
  expect(asked).toEqual([HANDLE])
})

const REGION: AskedQuestion = { header: "Region", question: "Where?", options: [], multiple: false, optional: false, default: [] }
const TOKEN: AskedQuestion = { ...REGION, header: "Token", question: "Paste the token", answer: { kind: "secret", name: "TOKEN" } }

test.each([
  ["a question", REGION, ASK_KINDS.question, "lucide-message-circle-question"],
  ["a secret", TOKEN, SECRET_ASK, "lucide-key-round"],
])("an open ask for %s names its kind with its own glyph", (_, question, label, glyph) => {
  const ask: Ask = { kind: "question", requestId: 1, nativeId: "q", message: "", questions: [question], source: null, subagentId: null }
  const item: ChatItem = { type: "ask", key: ASK_KEY, ask, settled: false }
  const row: TimelineRow = { kind: "ask", id: ASK_KEY, key: ASK_KEY, turn: "", size: "", footer: null }
  const host = document.body.appendChild(document.createElement("div"))
  root = createRoot(host)
  act(() =>
    root!.render(
      <TranscriptContext value={sourceOf([item])}>
        <TimelineItem row={row} />
      </TranscriptContext>
    )
  )
  const shown = host.querySelector('[data-testid="inline-ask"]')!

  expect([shown.querySelector(".font-medium")!.textContent, shown.querySelector("svg")!.classList.contains(glyph)]).toEqual([label, true])
})

/** The card of the background command `task`, shown live. */
function backgroundTask(task: Partial<TaskReport>): HTMLElement {
  const item: ChatItem = { type: "task", key: TASK_KEY, task: { sessionId: "s", taskId: TASK_ID, ...task } }
  const row: TimelineRow = { kind: "task", id: TASK_KEY, key: TASK_KEY, turn: "", size: "", footer: null }
  const host = document.body.appendChild(document.createElement("div"))
  root = createRoot(host)
  const store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
  })
  act(() =>
    root!.render(
      <StoreContext value={store}>
        <TranscriptContext value={sourceOf([item])}>
          <TimelineItem row={row} />
        </TranscriptContext>
      </StoreContext>
    )
  )
  return host.querySelector<HTMLElement>('[data-testid="background-task"]')!
}

test("a background command says the last line it printed and leads to its task, its whole command and output folded", () => {
  const card = backgroundTask({ command: `${COMMAND}\n--watch`, state: "running", output: `compiling\n${LAST_LINE}\n\n` })
  const link = card.querySelector<HTMLAnchorElement>(".delegation-summary a")!

  expect(card.querySelector(".delegation-label")!.textContent).toBe(COMMAND)
  expect(card.querySelector('[data-testid="delegation-status"]')!.textContent).toBe(STATE_LABELS.running)
  expect(card.querySelector('[data-testid="delegation-activity"]')!.textContent).toBe(LAST_LINE)
  expect([link.textContent, new URL(link.href, location.href).searchParams.get("task")]).toEqual([OPEN_IN_TASKS, TASK_ID])
  expect(card.querySelector(".delegation-body > details > summary")!.textContent).toBe(CHILD_DETAILS)
  expect(card.querySelector(".tool-details-body")).toBeNull()
})

test("a background command that failed says so on its head", () => {
  const card = backgroundTask({ command: COMMAND, state: "failed", exitCode: 1 })

  expect(card.querySelector('[data-testid="delegation-status"]')!.textContent).toBe(STATE_LABELS.failed)
  expect(card.querySelector(".delegation-head")!.getAttribute("data-tone")).toBe("failed")
  expect(card.querySelector('[data-testid="delegation-activity"]')).toBeNull()
})

const REFUSED_TEXT = "The provider refused the sign-in."
const NOTICE_KEY = "notice:1"
const GPU = testNodeId("gpu")
const WORK: RefusedAccount = { provider: "anthropic", name: "work", renewable: true }
const LENT: RefusedAccount = { ...WORK, name: "work (hub)", hubName: "work" }

/** The error of a turn on `node` refused with `account`, and every path its action asks. */
async function refusedTurn(account: RefusedAccount | null, node = SELF_NODE, services: ChatServices = { sessionId: "s1" }) {
  const asked: string[] = []
  const store = createAppStore({
    fetch: (path) => {
      asked.push(String(path))
      return new Promise(() => undefined)
    },
    storage: { getItem: () => "token", setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
  })
  store.setState({ sessions: { s1: { ...emptySession("s1", "/proj"), node } } })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  const item: ChatItem = { type: "notice", key: NOTICE_KEY, text: REFUSED_TEXT, ended: "error", signInRefused: { account } }
  const row: TimelineRow = { kind: "notice", id: NOTICE_KEY, key: NOTICE_KEY, turn: "", size: "", footer: null }
  const host = document.body.appendChild(document.createElement("div"))
  root = createRoot(host)
  await import("#web/chat/sign-in-action")
  await act(async () =>
    root!.render(
      <RouterContextProvider router={router}>
        <StoreContext value={store}>
          <TooltipProvider>
            <ServicesContext value={services}>
              <TranscriptContext value={sourceOf([item])}>
                <TimelineItem row={row} />
              </TranscriptContext>
            </ServicesContext>
          </TooltipProvider>
        </StoreContext>
      </RouterContextProvider>
    )
  )
  return { notice: host.querySelector<HTMLElement>('[data-testid="notice"]')!, asked }
}

test.each([
  ["this hub's own", WORK, SELF_NODE, SELF_NODE, "work"],
  ["the node's own", WORK, GPU, GPU, "work"],
  ["one the hub lends the node", LENT, GPU, SELF_NODE, "work"],
])("a turn refused with %s account signs in to it again where it is stored", async (_, account, node, signsInOn, name) => {
  const { notice, asked } = await refusedTurn(account, node)
  const button = notice.querySelector("button")!
  expect(button.textContent).toBe(SIGN_IN_AGAIN)

  await act(async () => button.click())

  expect(document.querySelector('[data-testid="hub-login"]')?.textContent).toContain(signInAgainTitle(name))
  expect(asked).toEqual([loginChoicesPath(signsInOn)])
})

test.each([
  [SELF_NODE, "/hub/providers"],
  [GPU, `/nodes/${GPU}/providers`],
])("a turn on %s refused with an account the server did not name leads to its providers", async (node, path) => {
  const link = (await refusedTurn(null, node)).notice.querySelector("a")!

  expect([link.textContent, new URL(link.href, location.href).pathname]).toEqual([OPEN_PROVIDERS, path])
})

test.each<[string, RefusedAccount | null, ChatServices]>([
  ["a key no login replaces", { ...WORK, renewable: false }, { sessionId: "s1" }],
  ["a conversation only watched", WORK, { sessionId: "s1", childConversation: true }],
  ["a side question", WORK, { sessionId: "s1", sideThread: true }],
])("a refused sign-in offers no action for %s", async (_, account, services) => {
  const { notice } = await refusedTurn(account, SELF_NODE, services)

  expect(notice.textContent).toBe(REFUSED_TEXT)
  expect(notice.querySelector("button, a")).toBeNull()
})
