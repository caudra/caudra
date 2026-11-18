import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { OpenTarget } from "@/chat/machine/messages"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { readLayout } from "#web/lib/layout"
import OrchestrationPanel, { OPEN_SESSION } from "#web/orchestration/panel"
import { appRouter } from "#web/router"
import type { ListedSession } from "@/sessions/api"
import { SESSION_ROW } from "#web/sessions/session-row"
import { createAppStore, StoreContext } from "@/store"

const LISTED = 10
const SHOWN = 8
const CHOSEN = 2
const TASKS = "tasks"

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

test("with no session open, the panel lists the sidebar's first sessions, and one opens on Tasks", async () => {
  const listed: ListedSession[] = Array.from({ length: LISTED }, (_, index) => ({ id: `s${index}`, cwd: "/work/app", title: `Session ${index}`, name: `s${index}` }))
  const store = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const open = mock((_session: OpenTarget) => undefined)
  store.setState({ connection: "online", listed, open })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <SidebarProvider>
            <OrchestrationPanel />
          </SidebarProvider>
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )

  const rows = [...container.querySelectorAll<HTMLElement>(SESSION_ROW)]
  expect(container.textContent).toContain(OPEN_SESSION)
  expect(rows.map((row) => row.getAttribute("data-session-id"))).toEqual(listed.slice(0, SHOWN).map((session) => session.id))
  act(() => rows[CHOSEN]!.click())

  expect(open.mock.calls).toEqual([[listed[CHOSEN]!]])
  expect(readLayout(localStorage, listed[CHOSEN]!.id).panel).toBe(TASKS)
})
