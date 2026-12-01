import { describe, expect, test } from "bun:test"

import { byteLength } from "@/composer/draft"
import { drawingFileOf, openDrawing, readOnlyReasons } from "./scene"
import { shownOnSlide, slideElements, slideFile, slidesOf } from "./slides"

const SIDE = 100
/** As many shapes as one slide draws, and twice as many are too much work to draw. */
const HEAVY_SHAPES = 4_000
const HEAVY_SIDE = 1_000

const frame = (id: string, name: string | null, x: number, y: number, side = SIDE) => ({ id, type: "frame", name, x, y, width: side, height: side })
const box = (id: string, x: number, y: number, extra: object = {}) => ({ id, type: "rectangle", x, y, width: 10, height: 10, ...extra })
const ids = (elements: readonly { id?: unknown }[]) => elements.map(({ id }) => id)

describe("slidesOf", () => {
  test("numbered frames come first by number, then the rest top to bottom and left to right", () => {
    const elements = [
      frame("right", null, 500, 0),
      frame("ten", "10 End", 0, 900),
      frame("two", "2. Goals", 0, 600),
      frame("low", "Appendix", 0, 300),
      frame("left", "Notes", 0, 0),
      frame("one", " 1 Intro", 900, 900),
    ]
    expect(ids(slidesOf(elements))).toEqual(["one", "two", "ten", "left", "right", "low"])
  })

  test("a deleted frame, a shape, and a frame reusing an earlier id are no slides", () => {
    const elements = [box("taken", 0, 0), frame("taken", "1 Copy", 0, 0), frame("gone", "2 Gone", 0, 0), box("shape", 0, 0), frame("kept", "3 Kept", 0, 0)]
    elements[2] = { ...elements[2], isDeleted: true } as never
    expect(ids(slidesOf(elements))).toEqual(["kept"])
  })

  test("a slide keeps its frame's name and area", () => {
    expect(slidesOf([frame("f", "1 Intro", 10, 20)])).toEqual([{ id: "f", name: "1 Intro", box: { left: 10, top: 20, width: SIDE, height: SIDE, points: [] } }])
  })
})

describe("slideElements", () => {
  test("a slide shows what overlaps its frame, held by it or not, and nothing outside", () => {
    const elements = [
      box("held", 10, 10, { frameId: "f" }),
      box("loose", 95, 95),
      box("heldOutside", 500, 500, { frameId: "f" }),
      box("deleted", 10, 10, { isDeleted: true }),
      frame("f", "1", 0, 0),
      frame("other", "2", 1000, 0),
    ]
    const [slide] = slidesOf(elements)
    expect(ids(slideElements(elements, slide))).toEqual(["held", "loose", "f"])
  })

  test("a shape counts by its turned area, so one that reaches into the frame only when turned is shown", () => {
    const upright = box("upright", SIDE + 5, -SIDE / 2, { width: 10, height: 2 * SIDE })
    const elements = [frame("f", "1", 0, 0), upright, { ...upright, id: "turned", angle: Math.PI / 2 }]
    expect(ids(slideElements(elements, slidesOf(elements)[0]))).toEqual(["f", "turned"])
  })
})

describe("shownOnSlide", () => {
  test("a slide shows its frame, what the frame holds, free shapes and arrows over it, and their labels, but not another frame or what it holds and clips", () => {
    const elements = [
      frame("f", "1", 0, 0),
      frame("other", "2", -SIDE, 0),
      box("held", 10, 10, { frameId: "f" }),
      { id: "heldLabel", type: "text", x: 12, y: 12, width: 5, height: 5, containerId: "held" },
      box("free", 50, 50),
      { id: "arrow", type: "arrow", x: 50, y: 50, width: 3 * SIDE, height: 0, frameId: null },
      box("spill", -20, 20, { width: 50, frameId: "other" }),
      { id: "spillLabel", type: "text", x: 5, y: 22, width: 5, height: 5, containerId: "spill" },
      box("gone", 20, 20, { frameId: "f", isDeleted: true }),
    ]
    const [slide] = slidesOf(elements)
    expect(ids(slideElements(elements, slide)), "the picture still prices everything over the frame").toContain("spill")
    expect(ids(shownOnSlide(elements, slide))).toEqual(["f", "held", "heldLabel", "free", "arrow"])
  })
})

describe("slideFile", () => {
  test("a slide keeps the drawing's background and only the images it shows", () => {
    const file = {
      type: "excalidraw",
      version: 2,
      appState: { viewBackgroundColor: "#fff9db" },
      elements: [frame("f", "1", 0, 0), box("shown", 10, 10, { type: "image", fileId: "in" }), box("far", 900, 900, { type: "image", fileId: "out" })],
      files: { in: { id: "in" }, out: { id: "out" } },
    }
    const slide = JSON.parse(slideFile(file, slidesOf(file.elements)[0]))
    expect(slide.appState).toEqual(file.appState)
    expect(ids(slide.elements)).toEqual(["f", "shown"])
    expect(Object.keys(slide.files)).toEqual(["in"])
  })

  test("each slide of a drawing too heavy to draw whole draws on its own", () => {
    const heavy = (slide: string, x: number) =>
      Array.from({ length: HEAVY_SHAPES }, (_, index) => box(`${slide}${index}`, x, 0))
    const elements = [...heavy("a", 0), frame("one", "1", 0, 0, HEAVY_SIDE), ...heavy("b", 3 * HEAVY_SIDE), frame("two", "2", 3 * HEAVY_SIDE, 0, HEAVY_SIDE)]
    const whole = drawingFileOf(elements)
    const opened = (text: string) => {
      const drawing = openDrawing(text, byteLength(text))
      return "refused" in drawing ? [drawing.refused] : readOnlyReasons(drawing)
    }
    expect(opened(whole)).not.toEqual([])
    for (const slide of slidesOf(elements)) expect(opened(slideFile(JSON.parse(whole), slide))).toEqual([])
  })
})
