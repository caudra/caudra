import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { RunningBrowser } from "@/browser/schema"
import { NO_BROWSERS, RunningBrowsers, STOP, STOP_BROWSER } from "./running"

const IDLE: RunningBrowser = { profile: "work", projects: [{ id: "p1", name: "shop", tabs: 0 }], pid: 42, memoryBytes: 3 * 1024 ** 2 }
const BUSY: RunningBrowser = { profile: "project-p2", projects: [{ id: "p2", name: "blog", tabs: 2 }], pid: 43, memoryBytes: null }
const REFUSED = "No browser runs with that profile"
const mounted: Root[] = []

globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function mount(running: RunningBrowser[], stopped = async (_profile: string) => {}) {
  let left = running
  const client = {
    running: mock(async () => left),
    stopBrowser: mock(async (profile: string) => {
      await stopped(profile)
      left = left.filter((browser) => browser.profile !== profile)
    }),
  }
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<RunningBrowsers client={client} close={() => undefined} />))
  return client
}

const button = (name: string) =>
  [...document.querySelectorAll<HTMLButtonElement>("button")].find((shown) => (shown.getAttribute("aria-label") ?? shown.textContent) === name)
const press = (name: string) => act(async () => button(name)!.click())
const rows = () => [...document.querySelectorAll("li")].map((row) => [...row.querySelectorAll("p")].map((line) => line.textContent))

test("each browser shows whose it is, its tabs and its memory", async () => {
  await mount([BUSY, IDLE])

  expect(rows()).toEqual([["blog", "Project profile · 2 tabs"], ["work", "shop · 0 tabs · 3 MB"]])
})

test("a browser without tabs stops at once", async () => {
  const client = await mount([IDLE])

  await press(`${STOP} work`)

  expect(client.stopBrowser.mock.calls).toEqual([[IDLE.profile]])
  expect(document.body.textContent).toContain(NO_BROWSERS)
})

test("a browser with open tabs stops only once the user confirms", async () => {
  const client = await mount([BUSY, IDLE])

  await press(`${STOP} blog`)
  const asked = document.querySelector('[role="alertdialog"]')!.textContent
  expect(client.stopBrowser).not.toHaveBeenCalled()
  await press(STOP_BROWSER)

  expect(asked).toContain("closes 2 tabs")
  expect(client.stopBrowser.mock.calls).toEqual([[BUSY.profile]])
  expect(rows().map(([title]) => title)).toEqual(["work"])
})

test("a refused stop says why and keeps the list", async () => {
  await mount([IDLE], async () => { throw new Error(REFUSED) })

  await press(`${STOP} work`)

  expect(document.querySelector('[role="alert"]')!.textContent).toBe(REFUSED)
  expect(rows()).toHaveLength(1)
})
