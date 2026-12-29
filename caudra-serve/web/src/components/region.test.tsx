import { afterEach, expect, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { crashText, Region, RELOAD, TRY_AGAIN } from "#web/components/region"
import { CRASH_PREFIX, crashDetails, LOG_CRASHES } from "#web/lib/crash-log"

const PART = "This panel"
const FAILURE = "The part is broken."
const NEIGHBOUR = "The rest of the page"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
let root: Root
afterEach(() => act(() => root.unmount()))

function page(broken: () => Error | null) {
  const host = document.createElement("div")
  const logged = spyOn(console, "error").mockImplementation(() => undefined)
  root = createRoot(host, LOG_CRASHES)
  const Part = () => {
    const error = broken()
    if (error !== null) throw error
    return "Works"
  }
  const show = (tab: string) => act(() => root.render(<>{NEIGHBOUR}<Region part={PART} resetKey={tab}><Part /></Region></>))
  const press = (name: string) => act(() => [...host.querySelectorAll("button")].find(({ textContent }) => textContent === name)!.click())
  return { host, logged, show, press }
}

test("a part that throws fails alone, is logged, and comes back on a retry or another tab", () => {
  let error: Error | null = new Error(FAILURE)
  const { host, logged, show, press } = page(() => error)
  try {
    show("first")
    expect(host.textContent).toContain(NEIGHBOUR)
    expect(host.textContent).toContain(crashText(PART))
    expect(host.textContent).toContain(FAILURE)
    expect(logged).toHaveBeenCalledWith(CRASH_PREFIX, error, expect.stringContaining("Part"))
    expect(crashDetails(error)).toContain("Components:")

    error = null
    press(TRY_AGAIN)
    expect(host.textContent).toBe(`${NEIGHBOUR}Works`)

    error = new Error(FAILURE)
    show("first")
    expect(host.textContent).toContain(crashText(PART))
    error = null
    show("second")
    expect(host.textContent).toBe(`${NEIGHBOUR}Works`)
  } finally {
    logged.mockRestore()
  }
})

test("a part that throws the same error after a retry offers to reload, as its file failed to load for good", () => {
  const failedImport = new Error(FAILURE)
  const { host, logged, show, press } = page(() => failedImport)
  try {
    show("first")
    press(TRY_AGAIN)
    expect([...host.querySelectorAll("button")].map(({ textContent }) => textContent)).toContain(RELOAD)
  } finally {
    logged.mockRestore()
  }
})
