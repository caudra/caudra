import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CLEAR_EMULATION, EmulationBadge, REMOVE_ROUTES, RoutesBadge } from "#web/browser/badges"
import { CACHE_OFF, THROTTLED_NETWORK, emulationLabel } from "#web/browser/model"
import type { ClientMessage, Tab } from "@/browser/schema"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const TAB = "tab_lab"
const OFFLINE = "The browser is reconnecting."
const NETWORK = { preset: null, offline: false, latencyMs: 100, downloadKbps: 500, uploadKbps: 500 }
const ROUTES: Tab["routes"] = [
  { id: "rt_1", url: "*/api/*", method: "POST", action: "block", remaining: null },
  { id: "rt_2", url: "*/slow", method: null, action: "delay", remaining: 2 },
]
const mounted: Root[] = []

afterEach(() => {
  for (const each of mounted.splice(0)) act(() => each.unmount())
  document.body.replaceChildren()
})

test.each([
  ["a preset network", { network: { ...NETWORK, preset: "slow-3g" as const }, cpu: null, cache: "enabled" as const }, "Slow 3G"],
  ["the agent's own network and the CPU", { network: NETWORK, cpu: 4, cache: "enabled" as const }, `${THROTTLED_NETWORK} · CPU 4×`],
  ["the cache alone", { network: null, cpu: null, cache: "disabled" as const }, CACHE_OFF],
  ["everything", { network: { ...NETWORK, preset: "offline" as const, offline: true }, cpu: 2.5, cache: "disabled" as const }, `Offline · CPU 2.5× · ${CACHE_OFF}`],
])("the emulation badge names %s", (_name, emulating, label) => {
  expect(emulationLabel(emulating)).toBe(label)
})

async function render(badge: (send: (message: ClientMessage) => void) => ReactNode, trigger: string) {
  const sent: ClientMessage[] = []
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(badge((message) => void sent.push(message))))
  await act(async () => document.querySelector<HTMLButtonElement>(`[data-testid=${trigger}]`)!.click())
  return sent
}

test("clearing the emulation asks the server to clear the tab's", async () => {
  const sent = await render(
    (send) => <EmulationBadge tab={TAB} emulating={{ network: null, cpu: 4, cache: "enabled" }} send={send} unavailable={null} />,
    "browser-emulating"
  )

  await act(async () => document.querySelector<HTMLButtonElement>("[data-testid=browser-clear-emulation]")!.click())

  expect(document.querySelector("[data-testid=browser-clear-emulation]")?.textContent).toBe(CLEAR_EMULATION)
  expect(sent).toEqual([{ type: "clearEmulation", id: TAB }])
})

test("the routes badge lists the tab's routes and removes them all", async () => {
  const sent = await render((send) => <RoutesBadge tab={TAB} routes={ROUTES} send={send} unavailable={null} />, "browser-routes")

  const listed = [...document.querySelectorAll("[data-testid=browser-route]")].map((row) => row.textContent)
  await act(async () => document.querySelector<HTMLButtonElement>("[data-testid=browser-clear-routes]")!.click())

  expect(listed).toEqual(["*/api/*block · POST", "*/slowdelay · Any method · 2 left"])
  expect(document.querySelector("[data-testid=browser-clear-routes]")?.textContent).toBe(REMOVE_ROUTES)
  expect(sent).toEqual([{ type: "clearRoutes", id: TAB }])
})

test("a badge sends nothing while the browser is away", async () => {
  const sent = await render((send) => <RoutesBadge tab={TAB} routes={ROUTES} send={send} unavailable={OFFLINE} />, "browser-routes")

  await act(async () => document.querySelector<HTMLButtonElement>("[data-testid=browser-clear-routes]")!.click())

  expect(sent).toEqual([])
})
