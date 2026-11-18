import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { LOADING_IMAGE } from "./client"
import { imageKey, images, readImage } from "./image-store"
import type { ImageMedia } from "@/media/model"
import { ImageThumbnail } from "./row"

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
