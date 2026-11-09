import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { tabId } from "@/center/model"
import { contextAttachment } from "@/composer/draft"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { Project } from "@/projects/api"
import { appRouter } from "@/router"
import { createAppStore, StoreContext, useApp, type AppStore } from "@/store"
import type { BrowserTab } from "./page"
import { SendTo, useSendTarget } from "./send-to"
import { attachmentsWaiting } from "./target"

const ROOT = "/work/app"
const OPEN = { id: "open", title: "Fix the login form", cwd: ROOT, updated_at: 1 }
const OTHER = { id: "other", title: "Try the redesign", cwd: ROOT, updated_at: 2 }
const LATER = { id: "later", title: "Started in the terminal", cwd: ROOT, updated_at: 3 }
const PROJECT: Project = { id: "app", root: ROOT, name: "app", worktrees: null, sessions: [OPEN, OTHER] }
const TAB: BrowserTab = { kind: "browser", node: SELF_NODE, project: PROJECT.id, page: "page-1" }
const ID = tabId(TAB)
const WAITING = 2

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function Harness() {
  const tab = useApp((state) => state.center.tabs[ID]) as BrowserTab
  const sendTarget = useSendTarget(tab)
  return (
    <>
      <SendTo id={ID} tab={tab} {...sendTarget} />
      <output>{sendTarget.target?.id}</output>
    </>
  )
}

async function mount() {
  const store: AppStore = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const newSession = mock(async (_cwd: string, _model?: string, _node?: NodeId, _instance?: string) => undefined)
  store.setState({ projectTree: [PROJECT], newSession })
  store.getState().openCenterTab(TAB)
  const router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${OPEN.id}`] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <Harness />
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  return { store, newSession, target: () => container.querySelector("output")!.textContent }
}

async function choose(name: string) {
  const trigger = document.querySelector<HTMLElement>('[aria-label^="Send to"]')!
  await act(async () => trigger.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 })))
  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitemradio"], [role="menuitem"]')].find(
    (node) => node.getAttribute("aria-label") === name || node.textContent?.startsWith(name)
  )
  expect(item).toBeDefined()
  await act(async () => item!.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" })))
}

test("a browser tab follows the open chat until a session is chosen for it", async () => {
  const { store, target } = await mount()
  expect(target()).toBe(OPEN.id)
  expect(document.querySelector('[aria-label^="Send to"]')!.getAttribute("aria-label")).toBe(`Send to ${OPEN.title}`)

  await choose(OTHER.title)
  expect(target()).toBe(OTHER.id)
  expect(store.getState().center.tabs[ID]).toEqual({ ...TAB, target: OTHER.id })

  await choose("Open chat")
  expect(target()).toBe(OPEN.id)
  expect(store.getState().center.tabs[ID]).toEqual(TAB)
})

test("the menu counts the attachments waiting in each session's draft", async () => {
  const { store } = await mount()
  const attachments = Array.from({ length: WAITING }, (_, index) => contextAttachment({ label: `#save ${index}`, text: "Save" }))
  act(() => store.getState().setDraft(OTHER.id, { text: "", attachments }))

  await choose(`${OTHER.title}, ${attachmentsWaiting(WAITING)}`)
  expect(store.getState().center.tabs[ID]).toEqual({ ...TAB, target: OTHER.id })
})

test("the menu lists the sessions the event stream told the project gained", async () => {
  const { store } = await mount()
  act(() => store.getState().hearProjects(SELF_NODE, [{ ...PROJECT, sessions: [...PROJECT.sessions, LATER] }]))

  await choose(LATER.title)
  expect(store.getState().center.tabs[ID]).toEqual({ ...TAB, target: LATER.id })
})

test("New session starts a chat in the project and follows it", async () => {
  const { store, newSession } = await mount()
  act(() => store.getState().setBrowserTarget(ID, OTHER.id))

  await choose(`New session in ${PROJECT.name}`)
  expect(newSession.mock.calls).toEqual([[ROOT, undefined, SELF_NODE, undefined]])
  expect(store.getState().center.tabs[ID]).toEqual(TAB)
})
