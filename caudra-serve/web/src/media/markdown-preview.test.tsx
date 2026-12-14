import { afterEach, beforeAll, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { SHOWN_LINES } from "@/chat/budget"
import { Markdown } from "#web/chat/markdown"
import type { FileMedia } from "@/media/model"
import type { FragmentReveal } from "@/store/center"
import { PreviewFragment } from "./markdown-links"
import MarkdownPreview from "./markdown-preview"
import { OUTLINE } from "./markdown-outline"
import { ALWAYS_REMOTE, BLOCK_REMOTE, blockedText, LOAD_REMOTE, REMOTE_ALLOWED_VIEW } from "./remote-content-bar"
import { MAX_IMAGES_IN_FLIGHT, REMOTE_IMAGES_ROUTE } from "./remote-image"
import { TEXT_CUT, TEXT_PREVIEW_BYTES } from "./resource"
import { OPEN_IMAGE } from "./row"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const FILE = "docs/README.md"
const ITEM: FileMedia = { kind: "markdown", title: "README.md", source: { type: "file", path: FILE, worktreeId: "w1" } }
const TEXT = [
  "# Guide",
  "",
  "Read [install](#install), [setup](./setup.md#run), [outside](../../x.md) and [web](https://example.com).",
  "",
  "![shot](img/shot.png) ![badge](https://example.com/badge.png)",
  "",
  "## Install",
  "",
  "Run it.",
  "",
  "## Usage",
].join("\n")
const PNG = "image/png"
const PIXEL = new Uint8Array([137, 80, 78, 71])
const OBJECT_URL = "blob:remote-image"
const NO_REFERRER = "no-referrer"
const UPSTREAM_FAILED = "The image server did not answer"
const BAD_GATEWAY = 502
const UNSUPPORTED_MEDIA = 415
const RASTER_ONLY = "Only raster images are supported."
const LAST_HEADING = "End"
const ENDING = `\n\n## ${LAST_HEADING}`
const mounted: Root[] = []
const spies: { mockRestore: () => void }[] = []

beforeAll(async () => {
  await import("#web/chat/html-markdown")
})

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  for (const spy of spies.splice(0)) spy.mockRestore()
  document.body.replaceChildren()
  localStorage.clear()
})

/** A node that remembers no file's remote content and a hub that answers each remote image with
 * `image`, recording every request. */
function serve(image: (signal: AbortSignal) => Response | Promise<Response> = () => new Response(new Blob([PIXEL], { type: PNG }), { headers: { "Content-Type": PNG } })) {
  const requests: { method: string; path: string; body: unknown }[] = []
  spies.push(spyOn(globalThis, "fetch").mockImplementation((async (input: RequestInfo | URL, init?: RequestInit) => {
    const path = String(input)
    const method = init?.method ?? "GET"
    requests.push({ method, path, body: typeof init?.body === "string" ? JSON.parse(init.body) : undefined })
    if (path === REMOTE_IMAGES_ROUTE) return image(init!.signal!)
    return Response.json({ remembered: false })
  }) as typeof fetch))
  return requests
}

/** Renders the preview of {@link TEXT} on a wide screen, and records each element scrolled into view. */
async function mount(props: Partial<Parameters<typeof MarkdownPreview>[0]> = {}, fragment: FragmentReveal | null = null) {
  const scrolled: Element[] = []
  if (!("mock" in globalThis.fetch)) serve()
  spies.push(spyOn(window, "matchMedia").mockImplementation(query => ({ matches: false, media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList))
  spies.push(spyOn(Element.prototype, "scrollIntoView").mockImplementation(function (this: Element) { scrolled.push(this) }))
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(<PreviewFragment value={fragment}><MarkdownPreview item={ITEM} contents={TEXT} {...props} /></PreviewFragment>))
  return { container, scrolled }
}

/** The innermost link or text that reads `text`. */
const link = (container: HTMLElement, text: string) => [...container.querySelectorAll<HTMLElement>("a, span")].findLast(element => element.textContent === text)!
const heading = (container: HTMLElement, text: string) => [...container.querySelectorAll("h1, h2")].find(element => element.textContent === text)!

test("headings get GitHub's anchors, which a link to a place in the file scrolls to", async () => {
  const { container, scrolled } = await mount()
  const install = heading(container, "Install")
  expect(install.id).toEndWith("-install")

  await act(async () => link(container, "install").click())

  expect(scrolled.length).toBe(1)
  expect(scrolled[0]).toBe(install)
})

test("a preview opened for a place in it scrolls there", async () => {
  const { container, scrolled } = await mount({}, { fragment: "usage", nonce: 1 })

  expect(scrolled.length).toBe(1)
  expect(scrolled[0]).toBe(heading(container, "Usage"))
})

test("a link to another file of the worktree opens it, with the place it names", async () => {
  const onOpenFile = mock((_path: string, _fragment: string | null) => undefined)
  const { container } = await mount({ onOpenFile })

  await act(async () => link(container, "setup").click())

  expect(onOpenFile.mock.calls).toEqual([["docs/setup.md", "run"]])
  expect(link(container, "outside").tagName).toBe("SPAN")
  expect(link(container, "web").getAttribute("href")).toBe("https://example.com/")
})

test("without a way to open files, a link to one stays text", async () => {
  const { container } = await mount()

  expect(link(container, "setup").tagName).toBe("SPAN")
})

test("an image beside the file shows, and a remote one stays a link that is counted", async () => {
  const onRemoteImages = mock((_count: number) => undefined)
  const { container } = await mount({ onRemoteImages })

  expect(container.querySelector(`[aria-label="${OPEN_IMAGE}shot"]`)).not.toBeNull()
  expect(container.textContent).toContain("Remote image: badge")
  expect(onRemoteImages.mock.calls.at(-1)).toEqual([1])
})

/** A file with two remote images from two hosts, at addresses no other test fetched. */
function remoteText(name: string) {
  return { text: `![${name}](https://images.test/${name}.png) and ![${name} cdn](https://cdn.test/${name}.png)`, url: `https://images.test/${name}.png` }
}

const button = (container: HTMLElement, label: string) => [...container.querySelectorAll("button")].find(element => element.textContent === label)!

test("blocked remote images name their count and hosts, and the bar offers to load them", async () => {
  const { text } = remoteText("blocked")
  const requests = serve()
  const { container } = await mount({ contents: text })

  expect(container.querySelector('[role="status"]')?.textContent).toContain(blockedText(2, ["images.test", "cdn.test"]))
  expect(button(container, ALWAYS_REMOTE)).toBeDefined()
  expect(container.querySelector("img")).toBeNull()
  expect(requests.filter(({ path }) => path === REMOTE_IMAGES_ROUTE)).toEqual([])
  expect(requests.map(({ path }) => path)).toEqual([`/api/n/self/worktrees/w1/remote-content?path=${encodeURIComponent(FILE)}`])
})

test("loading remote content once draws each remote image from the hub", async () => {
  const { text, url } = remoteText("once")
  const requests = serve()
  spies.push(spyOn(URL, "createObjectURL").mockImplementation(() => OBJECT_URL), spyOn(URL, "revokeObjectURL").mockImplementation(() => {}))
  const { container } = await mount({ contents: text })

  await act(async () => button(container, LOAD_REMOTE).click())

  const images = [...container.querySelectorAll("img")]
  expect(images.map(image => [image.getAttribute("src"), image.getAttribute("alt"), image.getAttribute("referrerpolicy")])).toEqual([[OBJECT_URL, "once", NO_REFERRER], [OBJECT_URL, "once cdn", NO_REFERRER]])
  const fetched = requests.filter(({ path }) => path === REMOTE_IMAGES_ROUTE)
  expect(fetched.map(({ method, body }) => [method, body])).toContainEqual(["POST", { url }])
  expect(fetched.length).toBe(2)
  expect(container.querySelector(`button[aria-label="${REMOTE_ALLOWED_VIEW}"]`)).not.toBeNull()
})

test("blocking remote images again stops current requests and drops queued ones", async () => {
  const signals: AbortSignal[] = []
  serve(signal => new Promise((_resolve, reject) => {
    signals.push(signal)
    signal.addEventListener("abort", () => reject(signal.reason), { once: true })
  }))
  const contents = Array.from({ length: MAX_IMAGES_IN_FLIGHT + 1 }, (_, index) => `![stop](https://stop.test/${index})`).join(" ")
  const { container } = await mount({ contents })
  await act(async () => button(container, LOAD_REMOTE).click())
  expect(signals).toHaveLength(MAX_IMAGES_IN_FLIGHT)
  await act(async () => container.querySelector<HTMLButtonElement>(`[aria-label="${REMOTE_ALLOWED_VIEW}"]`)!.click())
  await act(async () => button(document.body, BLOCK_REMOTE).click())
  expect(signals.map(signal => signal.aborted)).toEqual(Array(MAX_IMAGES_IN_FLIGHT).fill(true))
  expect(button(container, LOAD_REMOTE)).toBeDefined()
})

test.each([
  ["png", BAD_GATEWAY, UPSTREAM_FAILED],
  ["svg", UNSUPPORTED_MEDIA, RASTER_ONLY],
] as const)("a refused remote %s stays a link beside the hub's reason", async (extension, status, reason) => {
  const url = `https://images.test/refused.${extension}`
  serve(() => new Response(reason, { status }))
  const { container } = await mount({ contents: `![refused](${url})` })

  await act(async () => button(container, LOAD_REMOTE).click())

  expect(container.querySelector("img")).toBeNull()
  expect(container.querySelector(`a[href="${url}"]`)?.textContent).toBe("Remote image: refused")
  expect(container.textContent).toContain(`(${reason})`)
})

test("a chat message never fetches a remote image", async () => {
  const { text } = remoteText("chat")
  const requests = serve()
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)

  await act(async () => root.render(<Markdown text={text} />))

  expect(container.querySelector("img")).toBeNull()
  expect(container.textContent).toContain("Remote image: chat")
  expect(requests).toEqual([])
})

test("the outline lists the headings beside the preview, and an entry scrolls to its heading", async () => {
  const { container, scrolled } = await mount()
  expect(container.querySelector('[data-testid="markdown-outline"]')).toBeNull()

  await act(async () => container.querySelector<HTMLButtonElement>(`button[aria-label="${OUTLINE}"]`)!.click())
  const outline = container.querySelector('[data-testid="markdown-outline"]')!
  const entries = [...outline.querySelectorAll("button")]
  expect(entries.map(entry => entry.textContent)).toEqual(["Guide", "Install", "Usage"])

  await act(async () => entries[2]!.click())
  expect(scrolled.length).toBe(1)
  expect(scrolled[0]).toBe(heading(container, "Usage"))
})

test("a file longer than a chat page shows whole", async () => {
  const contents = Array.from({ length: SHOWN_LINES + 1 }, (_, index) => `Line ${index}`).join("\n\n") + ENDING
  const { container } = await mount({ contents })

  expect(heading(container, LAST_HEADING)).toBeDefined()
  expect(container.querySelector('[data-testid="show-more"]')).toBeNull()
})

test("a fetched file past the text preview's bytes shows whole", async () => {
  const text = "a".repeat(TEXT_PREVIEW_BYTES) + ENDING
  spies.push(spyOn(globalThis, "fetch").mockImplementation((async (input: RequestInfo | URL) =>
    String(input).includes("/remote-content") ? Response.json({ remembered: false }) : new Response(text)) as typeof fetch))
  const { container } = await mount({ contents: undefined })
  await act(async () => {})

  expect(heading(container, LAST_HEADING)).toBeDefined()
  expect(container.textContent).not.toContain(TEXT_CUT)
})

test("a document with one heading has no outline", async () => {
  const { container } = await mount({ contents: "# Only" })

  expect(container.querySelector(`button[aria-label="${OUTLINE}"]`)).toBeNull()
})
