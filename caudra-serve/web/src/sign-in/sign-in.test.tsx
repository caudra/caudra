import { afterEach, expect, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { SIGN_IN } from "@/sign-in/text"
import { createAppStore, DEVICE_TOKEN, INFO_PATH, LOGIN_PATH, StoreContext, type Fetch } from "@/store"
import { MainPane } from "#web/components/main-pane"

const REFUSED = "This sign-in link was used already or has expired."
const TOKEN = "device-token"
const WORKSPACE = "Workspace content"
const unauthorized = () => new Response(null, { status: 401 })
const info = () => Response.json({ version: "0.3.0", pid: 42, started_at: "", ephemeral: false })

globalThis.IS_REACT_ACT_ENVIRONMENT = true
let root: Root
afterEach(() => {
  act(() => root.unmount())
  document.body.replaceChildren()
  localStorage.removeItem(DEVICE_TOKEN)
})

async function open(code: string | null, serve: Fetch) {
  const store = createAppStore({
    fetch: (path, init) => path === LOGIN_PATH || path === INFO_PATH ? serve(path, init) : new Promise(() => {}),
    storage: localStorage,
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => {},
  })
  root = createRoot(document.body.appendChild(document.createElement("div")))
  await act(async () => {
    root.render(<StoreContext value={store}><MainPane>{WORKSPACE}</MainPane></StoreContext>)
    await store.getState().connect(code)
  })
}

test("a first visit offers a copyable command for each device", async () => {
  await open(null, async () => unauthorized())
  expect(document.querySelector("h1")?.textContent).toBe(SIGN_IN.heading)
  expect(document.querySelector('[role="status"]')).toBeNull()
  const clipboard = spyOn(navigator.clipboard, "writeText").mockResolvedValue()
  try {
    for (const { command, label } of SIGN_IN.rows) {
      expect(document.body.textContent).toContain(label)
      const button = document.querySelector<HTMLButtonElement>(`button[aria-label="Copy ${command}"]`)!
      await act(async () => button.click())
      expect(clipboard).toHaveBeenLastCalledWith(command)
      expect(button.getAttribute("aria-label")).toMatch(/copied/i)
    }
  } finally { clipboard.mockRestore() }
})

test.each([false, true])("a used link shows its refusal (valid token: %p)", async (signedIn) => {
  if (signedIn) localStorage.setItem(DEVICE_TOKEN, TOKEN)
  await open("used", async (path, init) => {
    if (path === LOGIN_PATH) return new Response(REFUSED, { status: 403 })
    return new Headers(init?.headers).get("Authorization") === `Bearer ${TOKEN}` ? info() : unauthorized()
  })
  expect(document.querySelector('[role="status"]')?.textContent).toContain(REFUSED)
  if (signedIn) {
    expect(document.body.textContent).toContain(SIGN_IN.stillSignedIn)
    expect(document.body.textContent).toContain(WORKSPACE)
    expect(document.querySelector("h1")).toBeNull()
  } else {
    expect(document.querySelector("h1")?.textContent).toBe(SIGN_IN.heading)
    expect(document.body.textContent).not.toContain(WORKSPACE)
  }
})

test.each([LOGIN_PATH, INFO_PATH])("Try again resumes sign-in after %s fails", async (failedPath) => {
  const posts: string[] = []
  let down = true
  await open("fresh", async (path, init) => {
    if (path === LOGIN_PATH) posts.push(JSON.parse(String(init?.body)).code)
    if (down && path === failedPath) throw new TypeError("Failed to fetch")
    if (path === LOGIN_PATH) return Response.json({ token: TOKEN })
    return new Headers(init?.headers).get("Authorization") === `Bearer ${TOKEN}` ? info() : unauthorized()
  })
  expect(document.querySelector('[role="status"]')?.textContent).toContain("The server isn't answering")
  const retry = [...document.querySelectorAll("button")].find((button) => button.textContent === SIGN_IN.retry)!
  down = false
  await act(async () => retry.click())
  expect(document.body.textContent).toContain(WORKSPACE)
  expect(posts).toEqual(failedPath === LOGIN_PATH ? ["fresh", "fresh"] : ["fresh"])
})
