import { jest } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { toast } from "sonner"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { PREVIEW_DELAY_MS } from "#web/spaces/reviewed-edit"
import { SPACES_PAGE, type SpacesSearch } from "#web/spaces/search"
import { SpacesPage } from "#web/spaces/spaces-page"
import { toastsFromNow } from "#web/test/toasts"
import type { LinkedNode } from "@/nodes/api"
import type { SpacesView } from "@/spaces/api"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { TEST_PAGE } from "@/test/page"
import type { SpacesHub } from "@/test/spaces"

/** More turns than any chain of answers and renders of these tests takes. */
const TURNS = 20

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

export const testId = (id: string, within: ParentNode = document) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)
/** Whether an element has the test ID `id`. Tests compare this, as the report of an unexpected element takes minutes. */
export const shows = (id: string, within?: ParentNode) => testId(id, within) !== null
export const testIds = (id: string, within: ParentNode = document) => [...within.querySelectorAll<HTMLElement>(`[data-testid="${id}"]`)]
/** What follows the name of `space` in each line that cuts the two apart. */
export const cutAfter = (space: string, within: ParentNode = document) =>
  [...within.querySelectorAll(".truncate")].filter(({ textContent }) => textContent === space).map(({ parentElement }) => parentElement!.lastElementChild!.textContent)
export const saveButton = () => testId("space-edit-save") as HTMLButtonElement
export const openTab = () => document.querySelector<HTMLElement>('[role="tabpanel"][data-state="active"]')
export const buttonNamed = (name: string) => [...document.querySelectorAll("button")].find(({ textContent }) => textContent === name) ?? null

export async function flush() {
  for (let turn = 0; turn < TURNS; turn++) await act(async () => undefined)
}

/** Lets the spaces of `hub` become `view` elsewhere, and the page read them. */
export async function changeElsewhere(hub: SpacesHub, store: AppStore, view: SpacesView) {
  hub.view = view
  await act(async () => store.getState().refreshSpaces())
  await flush()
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
    const { prototype } = element instanceof HTMLTextAreaElement ? HTMLTextAreaElement : HTMLInputElement
    Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(element, text)
    element!.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await flush()
}

const labels = (elements: HTMLElement[]) => elements.map(({ textContent }) => textContent)
const labelled = (elements: HTMLElement[], label: string) => elements.find(({ textContent }) => textContent === label) ?? null

async function optionsOf(select: HTMLElement | null) {
  await press(select, "Enter")
  return [...document.querySelectorAll<HTMLElement>('[role="option"]')]
}

async function actionsOf(trigger: HTMLElement | null) {
  await act(async () => void trigger!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 })))
  await flush()
  return [...document.getElementById(trigger!.getAttribute("aria-controls")!)!.querySelectorAll<HTMLElement>('[role="menuitem"]')]
}

export const offeredBy = async (select: HTMLElement | null) => labels(await optionsOf(select))
export const choose = async (select: HTMLElement | null, label: string) => press(labelled(await optionsOf(select), label), "Enter")
/** What the menu that `trigger` opens can do. */
export const menuOf = async (trigger: HTMLElement | null) => labels(await actionsOf(trigger))
export const pickFromMenu = async (trigger: HTMLElement | null, label: string) => click(labelled(await actionsOf(trigger), label))

/** A reader of what the toasts said since this call, each with whether it offers to undo it. */
export function toastsSaid() {
  const shown = toastsFromNow()
  return () => shown().map((entry) => ("title" in entry ? [entry.title, entry.action !== undefined] : []))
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

/** Opens the Spaces page at `search` of its address. */
export function openSpaces(hub: SpacesHub, search: SpacesSearch = {}, nodes: LinkedNode[] = []) {
  const asked = new URLSearchParams(Object.entries(search).map(([key, value]) => [key, String(value)]))
  return mount(hub, <SpacesPage />, { at: `${SPACES_PAGE}?${asked}`, nodes })
}

export function unmount() {
  jest.useRealTimers()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  toast.dismiss()
}
