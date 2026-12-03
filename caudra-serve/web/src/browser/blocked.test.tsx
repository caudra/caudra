import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { BlockedRequest } from "@/browser/schema"
import { BLOCKED_LOADING, BlockedRequests, COPY_BLOCKED_URL } from "#web/browser/blocked"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const OLDER: BlockedRequest = { url: "https://ads.example/banner.js", resource: "Script", reason: "easylist: ||ads.example^" }
const NEWER: BlockedRequest = { url: "https://pixel.example/p.gif", resource: "Image", reason: "easyprivacy: ||pixel.example^" }
const mounted: Root[] = []
let root: Root | null = null
let asked = 0
const ask = () => void asked++

afterEach(() => {
  for (const each of mounted.splice(0)) act(() => each.unmount())
  document.body.replaceChildren()
  asked = 0
  root = null
})

async function render(count: number, requests: BlockedRequest[] | null) {
  if (!root) {
    root = createRoot(document.body.appendChild(document.createElement("div")))
    mounted.push(root)
  }
  const shown = root
  await act(async () => shown.render(<BlockedRequests count={count} requests={requests} ask={ask} />))
}

const rows = () => [...document.querySelectorAll("[data-testid=browser-blocked-request]")].map((row) => row.textContent)

test("the list asks for the blocked requests when it opens and again as the count grows", async () => {
  await render(1, null)
  expect(asked).toBe(0)

  await act(async () => document.querySelector<HTMLButtonElement>("[data-testid=browser-blocked]")!.click())
  expect(asked).toBe(1)
  expect(document.body.textContent).toContain(BLOCKED_LOADING)

  await render(2, [OLDER, NEWER])
  expect(asked).toBe(2)
  expect(rows()).toEqual([
    `${NEWER.url}${NEWER.resource} · ${NEWER.reason}`,
    `${OLDER.url}${OLDER.resource} · ${OLDER.reason}`,
  ])
  expect(document.querySelectorAll(`[aria-label="${COPY_BLOCKED_URL}"]`)).toHaveLength(2)
})
