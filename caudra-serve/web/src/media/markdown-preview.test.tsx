import { afterEach, beforeAll, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { FileMedia } from "@/media/model"
import type { FragmentReveal } from "@/store/center"
import { PreviewFragment } from "./markdown-links"
import MarkdownPreview from "./markdown-preview"
import { OUTLINE } from "./markdown-outline"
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

/** Renders the preview of {@link TEXT} on a wide screen, and records each element scrolled into view. */
async function mount(props: Partial<Parameters<typeof MarkdownPreview>[0]> = {}, fragment: FragmentReveal | null = null) {
  const scrolled: Element[] = []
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

test("a document with one heading has no outline", async () => {
  const { container } = await mount({ contents: "# Only" })

  expect(container.querySelector(`button[aria-label="${OUTLINE}"]`)).toBeNull()
})
