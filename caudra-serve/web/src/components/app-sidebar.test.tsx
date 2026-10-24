import { expect, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"

import { AppSidebar } from "@/components/app-sidebar"
import { SidebarProvider } from "@/components/ui/sidebar"
import { createAppStore, StoreContext } from "@/store"

const NO_SESSIONS = "No sessions yet."
const NO_PROJECTS = "No projects yet."

function sidebarWith(activeSessionId: string | null): string {
  const store = createAppStore({
    fetch: async () => Response.json({}),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ activeSessionId })
  // A server render reads the store's initial state; this one renders now.
  store.getInitialState = store.getState
  return renderToStaticMarkup(
    <StoreContext.Provider value={store}>
      <SidebarProvider>
        <AppSidebar />
      </SidebarProvider>
    </StoreContext.Provider>
  )
}

test("the sidebar says there are no projects or sessions only while none is open", () => {
  expect(sidebarWith(null)).toContain(NO_SESSIONS)
  expect(sidebarWith(null)).toContain(NO_PROJECTS)
  expect(sidebarWith("s1")).not.toContain(NO_SESSIONS)
  expect(sidebarWith("s1")).not.toContain(NO_PROJECTS)
})
