import { afterEach, expect, jest, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { appRouter } from "#web/router"
import type { HtmlMedia } from "@/media/model"
import HtmlPreview from "./html-preview"
import { DRAFT_DELAY_MS } from "./page-frame"
import { LOAD_REMOTE } from "./remote-content-bar"

const CAPABILITIES = ["a", "b", "c", "d"].map((letter) => letter.repeat(43))
const PAGES = "/api/n/self/worktrees/tree/pages"
const NOT_FOUND = 404
const NO_CONTENT = 204
const SANDBOX = "allow-scripts allow-popups allow-popups-to-escape-sandbox"
const mounted: Root[] = []

globalThis.IS_REACT_ACT_ENVIRONMENT = true

type Request = { method: string; path: string; body: unknown }

afterEach(() => {
  jest.useRealTimers()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  mock.restore()
})

function page(): HtmlMedia {
  return { kind: "html", title: "index.html", source: { type: "file", path: "site/index.html", worktreeId: "tree" } }
}

function pageUrl(capability: string) {
  return `/f/self/worktrees/tree/page/${capability}/_/site/index.html`
}

/** A node that mints a new capability for each page and answers drafts with `draftStatus`. */
function node(draftStatus = NO_CONTENT) {
  const requests: Request[] = []
  let minted = 0
  spyOn(globalThis, "fetch").mockImplementation((async (input: RequestInfo | URL, init?: RequestInit) => {
    const path = String(input)
    const method = init?.method ?? "GET"
    const body = typeof init?.body === "string" && init.body.startsWith("{") ? JSON.parse(init.body) : init?.body
    requests.push({ method, path, body })
    if (method === "POST" && path === PAGES) {
      const capability = CAPABILITIES[minted++]
      const remote = { allowed: body.remote === "once", remembered: false }
      return Response.json({ url: pageUrl(capability), capability, remote })
    }
    if (method === "PUT" && path.endsWith("/draft")) return new Response(null, { status: draftStatus })
    return new Response(null, { status: NO_CONTENT })
  }) as typeof fetch)
  return requests
}

async function mount(item: HtmlMedia, contents?: string) {
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  const show = (next?: string) =>
    act(async () =>
      root.render(
        <RouterContextProvider router={router}>
          <HtmlPreview item={item} contents={next} />
        </RouterContextProvider>
      )
    )
  await show(contents)
  return { root, show }
}

const minted = (requests: Request[]) => requests.filter(({ method, path }) => method === "POST" && path === PAGES)
const drafts = (requests: Request[]) => requests.filter(({ method }) => method === "PUT")

test("a worktree page opens in a sandboxed frame at the address the node minted", async () => {
  const requests = node()
  await mount(page())
  const frame = document.querySelector("iframe")!
  expect(minted(requests).map(({ body }) => body)).toEqual([{ path: "site/index.html", remote: "default" }])
  expect(frame.getAttribute("src")).toBe(pageUrl(CAPABILITIES[0]))
  expect(frame.getAttribute("sandbox")).toBe(SANDBOX)
  expect(frame.getAttribute("referrerpolicy")).toBe("no-referrer")
  expect(frame.hasAttribute("srcdoc")).toBe(false)
})

test("a page lets go of its capability when it closes", async () => {
  const requests = node()
  const { root } = await mount(page())
  await act(async () => root.unmount())
  mounted.splice(0)
  expect(requests.filter(({ method }) => method === "DELETE").map(({ path }) => path)).toEqual([`${PAGES}/${CAPABILITIES[0]}`])
})

test("edits reach the page once typing rests, in one draft, and reload it at the same address", async () => {
  jest.useFakeTimers()
  const requests = node()
  const { show } = await mount(page(), "<p>a</p>")
  expect(minted(requests)[0].body).toMatchObject({ draft: "<p>a</p>" })
  const before = document.querySelector("iframe")
  await show("<p>ab</p>")
  await act(async () => jest.advanceTimersByTime(DRAFT_DELAY_MS / 2))
  await show("<p>abc</p>")
  await act(async () => jest.advanceTimersByTime(DRAFT_DELAY_MS - 1))
  expect(drafts(requests)).toEqual([])
  await act(async () => jest.advanceTimersByTime(1))
  expect(drafts(requests)).toEqual([{ method: "PUT", path: `${PAGES}/${CAPABILITIES[0]}/draft`, body: "<p>abc</p>" }])
  const after = document.querySelector("iframe")
  expect(after).not.toBe(before)
  expect(after?.getAttribute("src")).toBe(pageUrl(CAPABILITIES[0]))
  expect(minted(requests)).toHaveLength(1)
})

test("a draft the node no longer knows mints the page again with the edits", async () => {
  jest.useFakeTimers()
  const requests = node(NOT_FOUND)
  const { show } = await mount(page(), "<p>a</p>")
  await show("<p>b</p>")
  await act(async () => jest.advanceTimersByTime(DRAFT_DELAY_MS))
  expect(minted(requests).map(({ body }) => body)).toEqual([
    { path: "site/index.html", draft: "<p>a</p>", remote: "default" },
    { path: "site/index.html", draft: "<p>b</p>", remote: "default" }
  ])
  expect(document.querySelector("iframe")?.getAttribute("src")).toBe(pageUrl(CAPABILITIES[1]))
})

/** The window of the frame on the page, which the test DOM never loads, as one that hears what the
 * parent posts to it. */
function frameWindow() {
  const window = { postMessage: mock() } as unknown as Window
  Object.defineProperty(document.querySelector("iframe")!, "contentWindow", { value: window, configurable: true })
  return window
}

async function say(source: Window, message: object) {
  await act(async () => {
    window.dispatchEvent(new MessageEvent("message", { data: { type: "caudra:page", version: 1, ...message }, origin: "null", source }))
  })
}

test("links the page opens go to the file opener, and a spoofed window is not heard", async () => {
  node()
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  const opened = mock()
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <HtmlPreview item={page()} onOpenFile={opened} />
      </RouterContextProvider>
    )
  )
  const source = frameWindow()
  await say({} as Window, { kind: "open", path: "docs/spoofed.md", fragment: null })
  await say(source, { kind: "open", path: "docs/guide.md", fragment: "intro" })
  expect(opened.mock.calls).toEqual([["docs/guide.md", "intro"]])
})

test("a reloaded page returns to where it was scrolled", async () => {
  jest.useFakeTimers()
  node()
  const { show } = await mount(page(), "<p>a</p>")
  await say(frameWindow(), { kind: "ready", path: "site/index.html" })
  await say(frameWindow(), { kind: "scroll", fraction: 0.5, x: 0, y: 640 })
  await show("<p>b</p>")
  await act(async () => jest.advanceTimersByTime(DRAFT_DELAY_MS))
  const reloaded = frameWindow()
  await say(reloaded, { kind: "ready", path: "site/index.html" })
  expect(reloaded.postMessage).toHaveBeenCalledWith({ type: "caudra:page", version: 1, kind: "restore", x: 0, y: 640 }, "*")
})

test("remote content the page reports blocked loads once when asked", async () => {
  const requests = node()
  await mount(page())
  await say(frameWindow(), { kind: "blocked", remote: 3, hosts: ["cdn.example", "fonts.example", "img.example"], fetch: 0 })
  expect(document.body.textContent).toContain("Remote content blocked: 3 items from cdn.example, fonts.example (+1 more).")
  const load = [...document.querySelectorAll("button")].find((button) => button.textContent === LOAD_REMOTE)!
  await act(async () => load.click())
  expect(minted(requests).map(({ body }) => (body as { remote: string }).remote)).toEqual(["default", "once"])
  expect(document.body.textContent).not.toContain("Remote content blocked")
})
