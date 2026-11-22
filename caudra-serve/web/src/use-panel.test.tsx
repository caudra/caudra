import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, Profiler } from "react"
import { createRoot, type Root } from "react-dom/client"

import { appRouter, usePanel } from "#web/router"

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
