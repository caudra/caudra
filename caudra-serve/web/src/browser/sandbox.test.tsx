import { describe, expect, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"
import { startable } from "./model"
import { REFUSED_TITLE, SandboxRefused, UNSANDBOXED, UnsandboxedNotice } from "./sandbox"
import type { BrowserStatus } from "@/browser/schema"
import type { ReactElement } from "react"

const CAUSE = "Caudra runs as root"
const REFUSAL = `Chromium's sandbox cannot run here because ${CAUSE}.`
const STATUS: BrowserStatus = {
  executable: { path: "/opt/chrome/chrome", source: "config", flavor: "full" },
  missing: null,
  refused: null,
  unsandboxed: null,
  running: false,
  devtools: true,
  profile: null,
  filterLists: [],
  extensions: [],
  tabs: [],
  install: { state: "idle" },
}

function rendered(element: ReactElement) {
  const host = document.createElement("div")
  host.innerHTML = renderToStaticMarkup(element)
  return host
}

describe("browser sandbox", () => {
  test("a refusal is the panel's error state, with the server's reason", () => {
    const alert = rendered(<SandboxRefused reason={REFUSAL} />).querySelector('[role="alert"]')
    expect(alert?.querySelector("h2")?.textContent).toBe(REFUSED_TITLE)
    expect(alert?.querySelector("p")?.textContent).toBe(REFUSAL)
  })

  test("the unsandboxed notice names the cause and cannot be dismissed", () => {
    const notice = rendered(<UnsandboxedNotice cause={CAUSE} />)
    expect(notice.querySelector('[role="status"]')?.textContent).toBe(`${UNSANDBOXED} ${CAUSE}`)
    expect(notice.querySelector("button")).toBeNull()
  })

  test("a viewer starts the browser only when the sandbox does not refuse", () => {
    expect(startable(STATUS)).toBe(true)
    expect(startable({ ...STATUS, unsandboxed: CAUSE })).toBe(true)
    expect(startable({ ...STATUS, refused: REFUSAL })).toBe(false)
    expect(startable({ ...STATUS, executable: null })).toBe(false)
    expect(startable(null)).toBe(false)
  })
})
