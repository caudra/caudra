import { afterEach, expect, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { LOADING_IMAGE } from "./client"
import { imageKey, images, readImage } from "./image-store"
import { appRouter } from "#web/router"
import { isInline, outputMedia, type ImageMedia } from "@/media/model"
import { ImageThumbnail, InlineVisual } from "./row"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const TITLE = "[image: /tmp/test results/shot.png 66KB 1440x420]"
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  images.clear()
})

const item = (data: string): ImageMedia => ({ kind: "image", title: TITLE, source: { type: "base64", data: btoa(data), media_type: "image/png" } })

function mount(shown: ImageMedia) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(<ImageThumbnail item={shown} />))
  return root
}

const button = () => document.querySelector<HTMLButtonElement>("button")!

test("an inline SVG waits for the viewport and expands the exact stored version", async () => {
  const hash = "a".repeat(64)
  const [item] = outputMedia({ SvgRender: { title: "Layout", bytes: 1, media: { sha256: hash, bytes: 1 }, view_box: [0, 0, 300, 150] } })
  if (!isInline(item)) throw new Error("Expected an inline SVG")
  const router = appRouter(createMemoryHistory({ initialEntries: ["/sessions/test"] }))
  await router.load()
  const fetch = spyOn(globalThis, "fetch").mockResolvedValueOnce(Response.json({ url: `/f/self/media/${hash}/svg-frame?ticket=${"t".repeat(43)}` }))
  const Observer = globalThis.IntersectionObserver
  let enter: () => void
  globalThis.IntersectionObserver = class extends Observer {
    constructor(callback: IntersectionObserverCallback, options?: IntersectionObserverInit) {
      super(callback, options)
      enter = () => callback([{ isIntersecting: true } as IntersectionObserverEntry], this)
    }
  }
  try {
    const host = document.createElement("div")
    const root = createRoot(host)
    mounted.push(root)
    await act(async () => root.render(<RouterContextProvider router={router}><InlineVisual item={item} scope="tool:1" rowKey="visual:tool:1" /></RouterContextProvider>))
    expect(fetch).not.toHaveBeenCalled()
    await act(async () => {
      enter()
      await import("./svg-preview")
    })
    const frame = host.querySelector("iframe")!
    expect(frame.getAttribute("sandbox")).toBe("")
    expect(frame.parentElement?.style.aspectRatio).toBe("2 / 1")
    expect(fetch).toHaveBeenCalledTimes(1)
    await act(async () => host.querySelector<HTMLButtonElement>('[aria-label="Expand"]')!.click())
    expect(router.state.location.search).toMatchObject({ panel: "preview", artifact: "svg:Layout", media: hash, origin: "tool:1" })
  } finally {
    globalThis.IntersectionObserver = Observer
    fetch.mockRestore()
  }
})

test("an image read before shows in the first frame a view draws it, with no placeholder", async () => {
  const shown = item("read before")
  await readImage(shown.source, {})
  const first = mount(shown)
  act(() => first.unmount())

  mount(shown)
  const image = button().querySelector("img")!
  expect(image.getAttribute("src")).toBe(images.url(imageKey(shown.source))!)
  expect(image.getAttribute("alt")).toBe(TITLE)
  expect(image.getAttribute("decoding")).toBe("async")
  expect(button().getAttribute("aria-label")).toBe(`Open image: ${TITLE}`)
  expect(button().querySelector(".media-placeholder")).toBeNull()
})

test("an image never read keeps its box at the caption's shape until it comes near", () => {
  mount(item("never read"))

  expect(button().querySelector("img")).toBeNull()
  expect(button().textContent).toContain(LOADING_IMAGE)
  expect(button().style.aspectRatio).toStartWith(String(1440 / 420))
})
