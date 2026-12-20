import { afterEach, beforeEach, expect, jest, mock, spyOn, test, type Mock } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { drag, hold, lift, settled, touch, type At, type Finger } from "#web/test/touch"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { imageCache } from "./image-cache"
import { imageKey, images as shared, readImage } from "./image-store"
import { LOADING_IMAGE } from "./client"
import ImageViewer, { type Neighbours } from "./image-viewer"
import type { ImageMedia } from "@/media/model"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const WIDTH = 400
const Y = 300
const LEFT = [300, 289, 220, 150, 100]
const RIGHT = [100, 111, 180, 250, 300]
const image = (title: string): ImageMedia => ({ kind: "image", title, source: { type: "base64", data: btoa(title), media_type: "image/png" } })
const [FIRST, SECOND, THIRD, FOURTH] = ["first", "second", "third", "fourth"].map(image) as [ImageMedia, ImageMedia, ImageMedia, ImageMedia]
const AROUND_SECOND: Neighbours = { previous: FIRST, next: THIRD }
const AROUND_THIRD: Neighbours = { previous: SECOND, next: FIRST }
const AROUND_THIRD_OF_FOUR: Neighbours = { previous: SECOND, next: FOURTH }
const COARSE_POINTER = "(pointer: coarse)"
const NODE = testNodeId("node")
const STORED = { kind: "image", title: "viewed.jpg", source: { type: "media", sha256: "a".repeat(64), bytes: 5 } } satisfies ImageMedia
const PAST_BACKOFF = 2000
const mounted: Root[] = []
let drawn: Mock<(...args: unknown[]) => void>
let restore: (() => void)[] = []

beforeEach(() => {
  drawn = mock(() => undefined)
  const context = spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation((() => ({ drawImage: drawn })) as unknown as HTMLCanvasElement["getContext"])
  const media = spyOn(window, "matchMedia").mockImplementation(query => ({ matches: query === COARSE_POINTER, media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList)
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, "createImageBitmap")
  Object.defineProperty(globalThis, "createImageBitmap", { configurable: true, value: async () => ({ width: 100, height: 50, close: () => undefined }) })
  restore = [
    () => context.mockRestore(),
    () => media.mockRestore(),
    () => descriptor ? Object.defineProperty(globalThis, "createImageBitmap", descriptor) : Reflect.deleteProperty(globalThis, "createImageBitmap"),
  ]
})

afterEach(() => {
  jest.useRealTimers()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  shared.clear()
  for (const undo of restore.splice(0)) undo()
})

const stage = () => document.querySelector<HTMLElement>('[data-testid="image-stage"]')!
const track = () => stage().firstElementChild as HTMLElement
const peeks = () => [...document.querySelectorAll<HTMLElement>('[data-testid="image-peek"]')]
const across = (xs: number[]): At[] => xs.map(x => [x, Y])
const onStage = (init?: PointerEventInit): Finger => ({ target: stage(), init })
const translated = (x: number) => `translateX(${x}px)`
const reads = () => act(() => new Promise(resolve => setTimeout(resolve, 0)))

async function mount(item = SECOND, neighbours: Neighbours | undefined = AROUND_SECOND) {
  const move = mock((_direction: number) => undefined)
  const images = imageCache()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  const viewer = (shown: ImageMedia, beside = neighbours) => <ImageViewer key={shown.title} item={shown} neighbours={beside} move={move} images={images} />
  const render = async (shown: ImageMedia, beside = neighbours) => {
    await act(async () => root.render(viewer(shown, beside)))
    Object.defineProperty(stage(), "clientWidth", { configurable: true, value: WIDTH })
  }
  await render(item)
  await reads()
  /** Shows `shown` and runs its effects, but none of the reads they start. */
  const show = (shown: ImageMedia, beside = neighbours) => act(() => root.render(viewer(shown, beside)))
  return { move, images, render, show }
}

test.each(["Retry", "reconnect"])("after three failures %s recovers the viewer once", async (recovery) => {
  jest.useFakeTimers()
  const busy = () => new Response("<h1>Gateway</h1>", { status: 503 })
  const fetch = spyOn(globalThis, "fetch").mockResolvedValueOnce(busy()).mockResolvedValueOnce(busy()).mockResolvedValueOnce(busy())
    .mockResolvedValueOnce(new Response(new Blob(["image"], { type: "image/jpeg" })))
  restore.push(() => fetch.mockRestore())
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<ImageViewer item={STORED} />))
  for (let step = 0; step < 3; step++) await act(async () => jest.advanceTimersByTime(PAST_BACKOFF))
  expect(fetch).toHaveBeenCalledTimes(3)
  expect(stage().textContent).toContain("HTTP 503")
  expect(stage().textContent).not.toContain("<h1>")
  const retry = stage().querySelector("button")!
  expect(retry.textContent).toBe("Retry")
  await act(async () => {
    if (recovery === "Retry") retry.click()
    else window.dispatchEvent(new Event("online"))
  })
  expect(stage().querySelector("[role=status]")).toBeNull()
  expect(drawn).toHaveBeenCalledTimes(1)
  await act(async () => { window.dispatchEvent(new Event("online")) })
  expect(fetch).toHaveBeenCalledTimes(4)
})

test("an undecodable image is not fetched or decoded twice", async () => {
  const fetch = spyOn(globalThis, "fetch").mockResolvedValueOnce(new Response(new Blob(["image"], { type: "image/jpeg" })))
  restore.push(() => fetch.mockRestore())
  const decode = mock(async () => { throw new TypeError("Invalid image") })
  Object.defineProperty(globalThis, "createImageBitmap", { configurable: true, value: decode })
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<ImageViewer item={STORED} />))
  await act(async () => { window.dispatchEvent(new Event("online")) })
  expect(stage().textContent).toContain("Invalid image")
  expect(decode).toHaveBeenCalledTimes(1)
  expect(fetch).toHaveBeenCalledTimes(1)
})

test("a late response from a previous node cannot paint over the current image", async () => {
  let finish!: (response: Response) => void
  const first = new Promise<Response>((resolve) => { finish = resolve })
  const jpeg = () => new Response(new Blob(["image"], { type: "image/jpeg" }))
  const fetch = spyOn(globalThis, "fetch").mockReturnValueOnce(first).mockResolvedValueOnce(jpeg())
  restore.push(() => fetch.mockRestore())
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<ImageViewer item={STORED} />))
  await act(async () => root.render(<ImageViewer item={{ ...STORED, source: { ...STORED.source, node: NODE } }} />))
  expect(fetch.mock.calls[0][1]?.signal?.aborted).toBe(true)
  await act(async () => finish(jpeg()))
  expect(drawn).toHaveBeenCalledTimes(1)
  expect(shared.peek(imageKey(STORED.source))).toBeUndefined()
})

test("a workbench image reads from its own node without a media provider", async () => {
  const fetch = spyOn(globalThis, "fetch").mockResolvedValue(new Response(new Blob(["image"], { type: "image/png" })))
  restore.push(() => fetch.mockRestore())
  await mount({ kind: "image", title: "chart.png", source: { type: "file", path: "chart.png", worktreeId: "tree", node: NODE } })
  expect(fetch).toHaveBeenCalledTimes(1)
  expect(fetch.mock.calls[0][0]).toBe(`/api/n/${NODE}/worktrees/tree/read?path=chart.png`)
  expect(document.body.textContent).not.toContain(LOADING_IMAGE)
})

test("an image a thumbnail read opens from the shared store, ready to download at once", async () => {
  const fetch = spyOn(globalThis, "fetch").mockResolvedValue(new Response(new Blob(["image"], { type: "image/png" })))
  restore.push(() => fetch.mockRestore())
  const stored: ImageMedia = { kind: "image", title: "stored.png", source: { type: "media", sha256: "b".repeat(64), bytes: 5 } }
  await readImage(stored.source, {})
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)

  act(() => root.render(<ImageViewer item={stored} />))
  expect(document.body.textContent).not.toContain(LOADING_IMAGE)
  expect([...document.querySelectorAll("button")].find((button) => button.textContent === "Download")!.disabled).toBe(false)
  await reads()
  expect(fetch).toHaveBeenCalledTimes(1)
})

test("an open viewer redraws a file whose bytes changed while it showed the kept copy", async () => {
  const replies = [["one", '"first"'], ["two", '"second"']].map(([body, etag]) => new Response(new Blob([body], { type: "image/png" }), { headers: { ETag: etag } }))
  const fetch = spyOn(globalThis, "fetch").mockImplementation((async () => replies.shift()!) as unknown as typeof globalThis.fetch)
  restore.push(() => fetch.mockRestore())
  const decodedTexts: string[] = []
  Object.defineProperty(globalThis, "createImageBitmap", { configurable: true, value: async (blob: Blob) => {
    const text = await blob.text()
    decodedTexts.push(text)
    return { text, width: 100, height: 50, close: () => undefined }
  } })
  const file: ImageMedia = { kind: "image", title: "chart.png", source: { type: "file", path: "chart.png", worktreeId: "tree" } }
  await readImage(file.source, { node: SELF_NODE })
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)

  await act(async () => root.render(<ImageViewer item={file} />))
  await reads()
  await reads()
  expect(fetch).toHaveBeenCalledTimes(2)
  expect(decodedTexts).toEqual(["one", "two"])
  expect(drawn.mock.lastCall?.[0]).toMatchObject({ text: "two" })
})

test.each([
  ["left turns to the next", LEFT, -WIDTH, 1],
  ["right turns to the previous", RIGHT, WIDTH, -1],
])("a finger dragging the image %s image once it slides there", async (_, xs, slid, direction) => {
  const { move } = await mount()
  await drag(across(xs), onStage())

  expect(track().style.transform).toBe(translated(slid))
  expect(move).not.toHaveBeenCalled()
  await settled(track())
  expect(move.mock.calls).toEqual([[direction]])
})

test("while a finger drags, the images beside it peek in, drawn, hidden and inert", async () => {
  await mount()
  const before = drawn.mock.calls.length
  await hold(across([300, 289, 250]), onStage())

  expect(track().style.transform).toBe(translated(-39))
  expect(peeks().map(peek => peek.dataset.side)).toEqual(["previous", "next"])
  for (const peek of peeks()) {
    expect(peek.getAttribute("aria-hidden")).toBe("true")
    expect(peek.hasAttribute("inert")).toBe(true)
  }
  expect(drawn.mock.calls.length).toBe(before + 2)
})

test("a zoomed image pans instead of turning", async () => {
  const { move } = await mount()
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Zoom in"]')!.click())
  await drag(across(LEFT), onStage())

  expect(track().style.transform).toBe("")
  expect(peeks()).toEqual([])
  expect(move).not.toHaveBeenCalled()
})

test("a zoomed image stays zoomed when an image arrives beside it", async () => {
  const { render } = await mount(THIRD, AROUND_THIRD)
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Zoom in"]')!.click())
  const zoomed = document.querySelector(".media-toolbar")!.textContent

  await render(THIRD, AROUND_THIRD_OF_FOUR)
  expect(document.querySelector(".media-toolbar")!.textContent).toBe(zoomed)
})

test("a second finger gives the page back and pinches the image", async () => {
  const { move } = await mount()
  await hold(across([300, 289, 220]), onStage())
  const second = onStage({ pointerId: 2, isPrimary: false })
  await act(async () => touch("pointerdown", [100, Y], second))
  expect(track().style.transform).toBe("")

  await act(async () => touch("pointermove", [20, Y], second))
  await lift([220, Y], onStage())
  expect(stage().parentElement!.textContent).toContain("167%")
  expect(move).not.toHaveBeenCalled()
})

test("a mouse never drags the page", async () => {
  await mount()
  await hold(across(LEFT), onStage({ pointerType: "mouse" }))

  expect(track().style.transform).toBe("")
  expect(peeks()).toEqual([])
})

test("the image a finger turns to shows at once, read while it waited beside the one shown", async () => {
  const { show } = await mount()
  const before = drawn.mock.calls.length
  show(THIRD, AROUND_THIRD)

  expect(document.body.textContent).not.toContain(LOADING_IMAGE)
  expect(drawn.mock.calls.length).toBe(before + 1)
  await reads()
})

test("an image read ahead is dropped once it is no longer beside the one shown", async () => {
  const { images, render } = await mount()
  await render(THIRD, AROUND_THIRD_OF_FOUR)
  await reads()

  expect(images.known(imageKey(FIRST.source))).toBeUndefined()
  for (const kept of [SECOND, THIRD, FOURTH]) expect(images.known(imageKey(kept.source))).toBeDefined()
})
