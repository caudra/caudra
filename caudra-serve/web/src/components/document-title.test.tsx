import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { chatTab, worktreeKey, type CenterTab } from "@/center/model"
import { emptySession } from "@/chat/reducer"
import { SIGN_IN_TITLE, UNSAVED_MARK, useDocumentTitle } from "#web/components/document-title"
import { ENV_TITLE } from "@/env/text"
import { EVENTS_PATH } from "@/events/stream"
import { APP_TITLE } from "#web/lib/document-title"
import { SELF_NODE } from "@/lib/node"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "#web/workbench/editors"
import type { Document } from "@/workbench/model"

const SESSION = "s1"
const SESSION_TITLE = "Fix the login form"
const HUB = "home"
const CWD = "/home/me/orca"
const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const PATH = "src/model.ts"
const FILE: CenterTab = { kind: "file", ...WORKTREE, path: PATH }

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  retractWorkbench(KEY)
  document.body.replaceChildren()
})

function onlineStore(): AppStore {
  const store = createAppStore({
    fetch: async (path) => (path === EVENTS_PATH ? new Promise<Response>(() => undefined) : Response.json([])),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "online", sessions: { [SESSION]: { ...emptySession(SESSION, CWD), title: SESSION_TITLE } } })
  return store
}

function Title({ needing }: { needing: number }) {
  useDocumentTitle(needing)
  return null
}

async function mount(store: AppStore, needing = 0, path = "/") {
  const router = appRouter(createMemoryHistory({ initialEntries: [path] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <Title needing={needing} />
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
}

function editedFile(draft: string): Document {
  return { path: PATH, snapshot: { kind: "text", contents: "saved", hash: "h1" }, draft, revision: 0, saving: false, issue: null, error: null }
}

test("a focused chat names its session and directory after the count", async () => {
  const store = onlineStore()
  store.getState().openCenterTab(chatTab(SESSION, SELF_NODE), { focus: true })

  await mount(store, 2)

  expect(document.title).toBe(`(2) ${SESSION_TITLE} · orca · ${APP_TITLE}`)
})

test("a focused file names itself and its worktree, and marks unsaved changes", async () => {
  const store = onlineStore()
  store.getState().openCenterTab(FILE, { focus: true })
  publishWorkbench(KEY, { worktree: { root: CWD }, client: {}, workbench: { documents: { [PATH]: editedFile("saved") } } } as unknown as HostedWorkbench)
  await mount(store)
  expect(document.title).toBe(`model.ts · orca · ${APP_TITLE}`)

  await act(async () => publishWorkbench(KEY, { worktree: { root: CWD }, client: {}, workbench: { documents: { [PATH]: editedFile("edited") } } } as unknown as HostedWorkbench))

  expect(document.title).toBe(`${UNSAVED_MARK}model.ts · orca · ${APP_TITLE}`)
})

test.each([
  ["/hub/push", `Notifications · ${APP_TITLE}`],
  ["/nodes/self/providers", `Providers · ${HUB} · ${APP_TITLE}`],
  ["/nodes/self/env", `${ENV_TITLE} · ${HUB} · ${APP_TITLE}`],
])("the fleet page at %s names itself in place of the focused tab", async (path, title) => {
  const store = onlineStore()
  store.getState().openCenterTab(chatTab(SESSION, SELF_NODE), { focus: true })
  store.setState({ info: { version: "0.3.0", pid: 1, started_at: "", ephemeral: false, name: HUB } })

  await mount(store, 0, path)

  expect(document.title).toBe(title)
})

test("a signed-out page asks to sign in whatever tab is focused", async () => {
  const store = onlineStore()
  store.getState().openCenterTab(chatTab(SESSION, SELF_NODE), { focus: true })
  store.setState({ connection: "signed-out" })

  await mount(store)

  expect(document.title).toBe(`${SIGN_IN_TITLE} · ${APP_TITLE}`)
})
