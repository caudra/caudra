import { afterEach, expect, jest, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { appRouter } from "#web/router"
import type { HtmlMedia } from "@/media/model"
import HtmlPreview from "./html-preview"
import { DRAFT_DELAY_MS, KEEP_ALIVE_MS } from "./page-frame"
import { LOAD_REMOTE } from "./remote-content-bar"

const CAPABILITIES = ["a", "b", "c", "d"].map((letter) => letter.repeat(43))
const PAGES = "/api/n/self/worktrees/tree/pages"
const NOT_FOUND = 404
const NO_CONTENT = 204
const SANDBOX = "allow-scripts allow-popups"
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
function node(draftStatus: number | (() => Promise<number>) = NO_CONTENT, keepStatus = NO_CONTENT) {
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
    if (method === "PUT" && path.endsWith("/draft")) return new Response(null, { status: typeof draftStatus === "number" ? draftStatus : await draftStatus() })
    if (method === "POST" && path.endsWith("/keep")) return new Response(null, { status: keepStatus })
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
const keeps = (requests: Request[]) => requests.filter(({ method, path }) => method === "POST" && path.endsWith("/keep")).map(({ path }) => path)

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

test("keep renews only the mounted capability, and reload replaces it", async () => {
  jest.useFakeTimers()
  const requests = node()
  const { root } = await mount(page())
  await act(async () => jest.advanceTimersByTime(KEEP_ALIVE_MS - 1))
  expect(keeps(requests)).toEqual([])
  await act(async () => jest.advanceTimersByTime(1))
  await act(async () => jest.advanceTimersByTime(KEEP_ALIVE_MS))
  const first = `${PAGES}/${CAPABILITIES[0]}/keep`
  expect(keeps(requests)).toEqual([first, first])
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Reload preview"]')!.click())
  await act(async () => jest.advanceTimersByTime(KEEP_ALIVE_MS))
  await act(async () => root.render(null))
  await act(async () => jest.advanceTimersByTime(KEEP_ALIVE_MS))
  expect(keeps(requests)).toEqual([first, first, `${PAGES}/${CAPABILITIES[1]}/keep`])
})

test("keep re-mints a missing capability with the latest contents", async () => {
  jest.useFakeTimers()
  const requests = node(NO_CONTENT, NOT_FOUND)
  await mount(page(), "draft")
  await act(async () => jest.advanceTimersByTime(KEEP_ALIVE_MS))
  expect(document.querySelector("iframe")?.getAttribute("src")).toBe(pageUrl(CAPABILITIES[1]))
  expect(minted(requests)[1].body).toMatchObject({ draft: "draft" })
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

test("undoing to the acknowledged text waits for the pending write and restores the server draft", async () => {
  jest.useFakeTimers()
  const replies: ((status: number) => void)[] = []
  const requests = node(() => new Promise(resolve => replies.push(resolve)))
  const { show } = await mount(page(), "original")
  const before = document.querySelector("iframe")
  await show("changed")
  await act(async () => jest.advanceTimersByTime(DRAFT_DELAY_MS))
  await show("intermediate")
  await act(async () => jest.advanceTimersByTime(DRAFT_DELAY_MS))
  await show("original")
  expect(drafts(requests).map(({ body }) => body)).toEqual(["changed"])
  await act(async () => replies.shift()!(NO_CONTENT))
  expect(drafts(requests).map(({ body }) => body)).toEqual(["changed", "original"])
  await act(async () => replies.shift()!(NO_CONTENT))
  expect(document.querySelector("iframe")).not.toBe(before)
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
  Object.defineProperty(liveFrame()!, "contentWindow", { value: window, configurable: true })
  return window
}

const liveFrame = () => document.querySelector<HTMLIFrameElement>("iframe:not([inert])")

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
  await say(source, { kind: "ready", path: "site/index.html" })
  expect(source.postMessage).toHaveBeenCalledWith({ type: "caudra:page", version: 1, kind: "embed", files: true }, "*")
  await say({} as Window, { kind: "open", path: "docs/spoofed.md", fragment: null })
  await say(source, { kind: "open", path: "docs/guide.md", fragment: "intro" })
  expect(opened.mock.calls).toEqual([["docs/guide.md", "intro"]])
})

test("an embedded preview without a file opener only brokers external web links from its frame", async () => {
  node()
  await mount(page())
  const source = frameWindow()
  const opened = spyOn(window, "open").mockReturnValue(null)
  await say(source, { kind: "ready", path: "site/index.html" })
  expect(source.postMessage).toHaveBeenCalledWith({ type: "caudra:page", version: 1, kind: "embed", files: false }, "*")
  const url = "https://example.test/guide"
  await say({} as Window, { kind: "external", url })
  await say(source, { kind: "external", url: "file:///example" })
  await say(source, { kind: "external", url })
  expect(opened.mock.calls).toEqual([[url, "_blank", "noopener,noreferrer"]])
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

test("a reloading page stays on screen, out of reach, until the next one is ready", async () => {
  node()
  await mount(page())
  await say(frameWindow(), { kind: "ready", path: "site/index.html" })
  const shown = liveFrame()
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Reload preview"]')!.click())
  const frames = [...document.querySelectorAll("iframe")]
  expect(frames).toHaveLength(2)
  expect(frames[0]).toBe(shown!)
  expect(frames[0].hasAttribute("inert")).toBe(true)
  expect(liveFrame()?.getAttribute("src")).toBe(pageUrl(CAPABILITIES[1]))
  expect(document.body.textContent).not.toContain("Loading preview")
  await say(frameWindow(), { kind: "ready", path: "site/index.html" })
  expect([...document.querySelectorAll("iframe")]).toEqual([liveFrame()!])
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
