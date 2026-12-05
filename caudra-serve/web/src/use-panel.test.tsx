import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, Profiler } from "react"
import { createRoot, type Root } from "react-dom/client"

import { appRouter, useCloseFleetDocs, usePanel } from "#web/router"

const PANEL = "files"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function Reader() {
  return usePanel().panel
}

test("a navigation that leaves the panel's search as it was leaves its readers undrawn", async () => {
  const router = appRouter(createMemoryHistory({ initialEntries: [`/?panel=${PANEL}`] }))
  await router.load()
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  const commits = { count: 0 }
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <Profiler id="reader" onRender={() => commits.count++}>
          <Reader />
        </Profiler>
      </RouterContextProvider>
    )
  )
  commits.count = 0

  await act(async () => router.navigate({ to: "/", search: { panel: PANEL, unread: "1" } as never }))

  expect(router.state.location.search).toMatchObject({ unread: "1" })
  expect(container.textContent).toBe(PANEL)
  expect(commits.count).toBe(0)
})

test.each([
  ["goes back with the page kept", "tasks", "/"],
  ["opens the Docs panel beside the page", "docs", "/hub/devices"],
] as const)("a fleet page leaves the workspace's panel undrawn, and showing a panel from it %s", async (_, panel, pathname) => {
  const history = createMemoryHistory({ initialEntries: [`/?panel=${PANEL}`] })
  const router = appRouter(history)
  await router.load()
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  const commits = { count: 0 }
  let shown: ReturnType<typeof usePanel> | null = null
  function Holder() {
    shown = usePanel()
    return shown.panel
  }
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <Profiler id="reader" onRender={() => commits.count++}>
          <Holder />
        </Profiler>
      </RouterContextProvider>
    )
  )
  commits.count = 0

  await act(async () => router.navigate({ to: "/hub/devices" }))
  expect(container.textContent).toBe(PANEL)
  expect(commits.count).toBe(0)

  await act(async () => shown!.setPanel(panel))
  await act(async () => router.load())

  expect(router.state.location.pathname).toBe(pathname)
  expect(container.textContent).toBe(panel)
  expect(history.length).toBe(3)
})

test("the Docs panel opens and closes beside a page whose address holds its own search, which stays", async () => {
  const router = appRouter(createMemoryHistory({ initialEntries: ["/usage?range=%227d%22&model=%22anthropic%2Fopus%22"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  let shown: { panel: ReturnType<typeof usePanel>; close: () => void } | null = null
  function Holder() {
    shown = { panel: usePanel(), close: useCloseFleetDocs() }
    return null
  }
  await act(async () => root.render(<RouterContextProvider router={router}><Holder /></RouterContextProvider>))

  await act(async () => shown!.panel.setPanel("docs", { doc: "serve" }))
  expect(router.state.location.search).toEqual({ range: "7d", model: "anthropic/opus", panel: "docs", doc: "serve" })

  await act(async () => shown!.close())
  expect(router.state.location.search).toEqual({ range: "7d", model: "anthropic/opus", doc: "serve" })
})
