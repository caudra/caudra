import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { activeTab, HOME, tabId } from "@/center/model"
import { newChatTab } from "#web/center/tab-menu"
import { Shortcuts } from "#web/components/shortcuts"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import type { ListedSession } from "@/sessions/api"
import { createAppStore, StoreContext } from "@/store"
import { drawnWith } from "#web/test/drawn"

const SESSION: ListedSession = { id: "s1", cwd: "/repo", title: null, name: "fix the build" }

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function mountShortcuts() {
  const store = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "online", listed: [SESSION] })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <TooltipProvider>
            <SidebarProvider>
              <Shortcuts>{null}</Shortcuts>
            </SidebarProvider>
          </TooltipProvider>
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  return { store, container }
}

test("a listed session that changes but needs nobody leaves the shortcuts as they were", async () => {
  const { store, container } = await mountShortcuts()
  const before = drawnWith(container, Shortcuts)

  await act(async () => store.setState({ listed: [{ ...SESSION, name: "fix the build again" }] }))

  expect(drawnWith(container, Shortcuts)).toBe(before)
})

test("switching the shown tab leaves the shortcuts as they were", async () => {
  const { store, container } = await mountShortcuts()
  const chat = newChatTab(store.getState())
  await act(async () => {
    const { openCenterTab, center } = store.getState()
    openCenterTab(HOME, { group: center.activeGroup, focus: true })
    openCenterTab(chat, { group: center.activeGroup, focus: true })
  })
  const before = drawnWith(container, Shortcuts)

  await act(async () => store.getState().focusCenterTab(tabId(HOME)))

  expect(activeTab(store.getState().center)).toBe(tabId(HOME))
  expect(drawnWith(container, Shortcuts)).toBe(before)
})
