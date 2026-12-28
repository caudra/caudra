import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { readLayout, saveLayout } from "#web/lib/layout"
import { appRouter, usePanel } from "#web/router"
import { emptySession } from "@/chat/reducer"
import { NO_USAGE } from "@/chat/turns"
import type { ChatItem, ChatSession } from "@/chat/types"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { useArtifactAutoOpen } from "./auto-open"
import { ARTIFACTS_AUTO_OPEN_KEY } from "./auto-open-setting"

const SESSION = "session-1"
const OTHER_SESSION = "session-2"
const TURN = "turn:1"
const NEXT_TURN = "turn:2"
const TITLE = "Build report"
const REPORT_ID = `page:${TITLE}`
const [FIRST, SECOND] = ["a", "b"].map((digit) => digit.repeat(64))

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  localStorage.clear()
})

function page(key: string, sha256: string, display?: "inline" | "artifact", title = TITLE): ChatItem {
  return { type: "tool", key, id: key, early: null, call: { structured: { output: { HtmlRender: { title, display, media: { sha256, bytes: 1 }, bytes: 1 } } } } } as unknown as ChatItem
}

/** The session with `items` in its last turn, `turn`, still running. */
function showing(items: ChatItem[], ready: boolean, turn = TURN): ChatSession {
  return {
    ...emptySession(SESSION, "/project"),
    readiness: ready ? "ready" : "loading",
    entities: Object.fromEntries(items.map((item) => [item.key, item])),
    turns: {
      order: [turn],
      byId: { [turn]: { id: turn, prompt: null, items: items.map((item) => item.key), state: "running", startedAt: null, endedAt: null, usage: NO_USAGE } },
      owner: {},
      revs: {},
      minted: 0
    }
  }
}

let unseen: readonly string[] = []
let setPanel: ReturnType<typeof usePanel>["setPanel"] = () => {}

function Watcher() {
  unseen = useArtifactAutoOpen(false)
  setPanel = usePanel().setPanel
  return null
}

async function mount(session: ChatSession) {
  const store: AppStore = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined
  })
  store.setState({ sessions: { [SESSION]: session } })
  const router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}`] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <Watcher />
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  const show = async (next: ChatSession) => {
    await act(async () => store.setState({ sessions: { [SESSION]: next } }))
  }
  return { router, show }
}

test("inline results neither open the panel nor hide the last deliverable in a mixed update", async () => {
  const { router, show } = await mount(showing([], true))
  const inline = page("1", FIRST, "inline", "Chart")
  await show(showing([inline], true))
  expect(router.state.location.search).not.toHaveProperty("panel")
  await show(showing([inline, page("2", SECOND, "artifact"), page("3", SECOND, "inline", "Table")], true))
  expect(router.state.location.search).toMatchObject({ panel: "preview", artifact: REPORT_ID })
})

test("the panel opens the full version when a same-title inline revision follows it", async () => {
  const { router, show } = await mount(showing([], true))
  await show(showing([page("1", FIRST), page("2", SECOND, "inline")], true))
  expect(router.state.location.search).toMatchObject({ panel: "preview", artifact: REPORT_ID, media: FIRST, origin: "1" })
})

test("a page the running turn renders opens beside the chat", async () => {
  const { router, show } = await mount(showing([], true))
  await show(showing([page("1", FIRST)], true))
  expect(router.state.location.search).toMatchObject({ panel: "preview", artifact: REPORT_ID })
})

test.each([
  ["while it loads", [page("1", FIRST)]],
  ["as it answers", []]
])("pages a load replays %s leave the panel closed", async (_, loading) => {
  const { router, show } = await mount(showing(loading, false))
  await show(showing([page("1", FIRST)], true))
  expect(router.state.location.search).not.toHaveProperty("panel")
})

test("the setting turned off leaves the panel closed", async () => {
  localStorage.setItem(ARTIFACTS_AUTO_OPEN_KEY, "off")
  const { router, show } = await mount(showing([], true))
  await show(showing([page("1", FIRST)], true))
  expect(router.state.location.search).not.toHaveProperty("panel")
})

test("a panel the user closed stays closed in later turns until they open it again", async () => {
  const { router, show } = await mount(showing([], true))
  await show(showing([page("1", FIRST)], true))
  await act(async () => setPanel("chat"))
  await show(showing([page("2", SECOND)], true, NEXT_TURN))
  expect(router.state.location.search).toMatchObject({ panel: "chat" })
  expect(readLayout(localStorage, SESSION)).toMatchObject({ artifactsClosed: true })

  await act(async () => setPanel("preview"))
  expect(readLayout(localStorage, SESSION)).not.toHaveProperty("artifactsClosed")
})

test("a panel closed before a reload stays closed after it", async () => {
  saveLayout(localStorage, SESSION, { panel: "chat", artifactsClosed: true })
  const { router, show } = await mount(showing([], true))
  await show(showing([page("1", FIRST)], true))
  expect(router.state.location.search).not.toHaveProperty("panel")
})

test("an open panel stays on the artifact it shows", async () => {
  const { router, show } = await mount(showing([], true))
  await show(showing([page("1", FIRST)], true))
  await show(showing([page("1", FIRST), page("2", SECOND, "artifact", "Other")], true))
  expect(router.state.location.search).toMatchObject({ panel: "preview", artifact: REPORT_ID })
})

test("leaving a session that shows Artifacts does not count as closing it", async () => {
  const { router } = await mount(showing([], true))
  await act(async () => setPanel("preview"))
  await act(async () => router.navigate({ to: "/sessions/$sessionId", params: { sessionId: OTHER_SESSION }, search: { panel: "chat" } }))
  for (const session of [SESSION, OTHER_SESSION]) expect(readLayout(localStorage, session)).not.toHaveProperty("artifactsClosed")
})

test("what the agent makes counts as new until the panel shows it or closes", async () => {
  localStorage.setItem(ARTIFACTS_AUTO_OPEN_KEY, "off")
  const { show } = await mount(showing([page("0", FIRST, undefined, "Before")], true))
  expect(unseen).toEqual([])
  await show(showing([page("0", FIRST, undefined, "Before"), page("1", FIRST), page("2", SECOND, "inline", "Chart"), page("3", FIRST, undefined, "Other")], true))
  expect(unseen).toEqual([REPORT_ID, "page:Chart", "page:Other"])
  await act(async () => setPanel("preview", { artifact: REPORT_ID }))
  expect(unseen).toEqual(["page:Chart", "page:Other"])
  await act(async () => setPanel("chat"))
  expect(unseen).toEqual([])
})

test("an artifact that opens the panel never counts as new", async () => {
  const { show } = await mount(showing([], true))
  await show(showing([page("1", FIRST)], true))
  expect(unseen).toEqual([])
})
