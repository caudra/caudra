import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { Shortcuts } from "#web/components/shortcuts"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import type { ListedSession } from "@/sessions/api"
import { createAppStore, StoreContext } from "@/store"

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

type Fiber = { child: Fiber | null; sibling: Fiber | null; type: unknown; memoizedState: unknown }

/** The hooks the component `type` under `container` drew with last: a
 * component that draws again holds new ones, one that bails out the same. */
function drawnWith(container: Element, type: unknown): unknown {
  const key = Object.keys(container).find((name) => name.startsWith("__reactContainer$"))!
  const find = (fiber: Fiber | null): Fiber | null => {
    for (let at = fiber; at; at = at.sibling) {
      if (at.type === type) return at
      const found = find(at.child)
      if (found) return found
    }
    return null
  }
  return find((container as unknown as Record<string, { stateNode: { current: Fiber } }>)[key]!.stateNode.current)!.memoizedState
}

test("a listed session that changes but needs nobody leaves the shortcuts as they were", async () => {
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
  const before = drawnWith(container, Shortcuts)

  await act(async () => store.setState({ listed: [{ ...SESSION, name: "fix the build again" }] }))

  expect(drawnWith(container, Shortcuts)).toBe(before)
})
