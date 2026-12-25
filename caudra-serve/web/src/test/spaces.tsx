import { jest } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { toast } from "sonner"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { PREVIEW_DELAY_MS } from "#web/spaces/reviewed-edit"
import type { LinkedNode } from "@/nodes/api"
import { createAppStore, StoreContext } from "@/store"
import { TEST_PAGE } from "@/test/page"
import type { SpacesHub } from "@/test/spaces"

/** More turns than any chain of answers and renders of these tests takes. */
const TURNS = 20

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

export const testId = (id: string, within: ParentNode = document) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)
export const testIds = (id: string, within: ParentNode = document) => [...within.querySelectorAll<HTMLElement>(`[data-testid="${id}"]`)]
export const saveButton = () => testId("space-edit-save") as HTMLButtonElement

export async function flush() {
  for (let turn = 0; turn < TURNS; turn++) await act(async () => undefined)
}

/** Lets the pause after the last change of a draft run out, so its preview is asked for and answered. */
export async function pause(ms = PREVIEW_DELAY_MS) {
  await act(async () => void jest.advanceTimersByTime(ms))
  await flush()
}

export async function click(element: HTMLElement | null) {
  await act(async () => element!.click())
  await flush()
}

export async function press(element: HTMLElement | null, key: string) {
  await act(async () => void element!.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })))
  await flush()
}

export async function type(element: HTMLElement | null, text: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(element, text)
    element!.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await flush()
}

/** Picks the option `label` of the select `trigger` opens. */
export async function choose(trigger: HTMLElement | null, label: string) {
  await press(trigger, "Enter")
  await press([...document.querySelectorAll<HTMLElement>('[role="option"]')].find((option) => option.textContent === label) ?? null, "Enter")
}

/** Renders `children` at the address `at` of a browser whose hub answers as `hub` and links `nodes`. Timers stand still
 * but for `pause`. */
export async function mount(hub: SpacesHub, children: ReactNode, { at = "/", nodes = [] }: { at?: string; nodes?: LinkedNode[] } = {}) {
  const store = createAppStore({
    page: TEST_PAGE,
    fetch: hub.fetch,
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (run) => queueMicrotask(run),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ nodeListing: { kind: "listed", nodes } })
  await store.getState().refreshSpaces()
  const router = appRouter(createMemoryHistory({ initialEntries: [at] }))
  await router.load()
  jest.useFakeTimers()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider>{children}</TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await flush()
  return { store, router }
}

export function unmount() {
  jest.useRealTimers()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  toast.dismiss()
}
