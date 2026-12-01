import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { compareDrawings, countsText, detailText, MAX_LISTED_CHANGES, parsedDrawing, unionFrame, type Detail, type ParsedDrawing } from "./compare"
import { NOT_DRAWING } from "./scene"

const box = (id: string, extra: object = {}) => ({ id, type: "rectangle", x: 0, y: 0, width: 10, height: 10, strokeColor: "#1e1e1e", index: "a0", seed: 1, version: 1, versionNonce: 1, updated: 1, ...extra })
const drawing = (elements: object[], background = "#ffffff"): ParsedDrawing => parsedDrawing(JSON.stringify({ type: "excalidraw", elements, appState: { viewBackgroundColor: background } }))
const details = (old: object, next: object) => compareDrawings(drawing([old]), drawing([next])).changes.flatMap((change) => change.details)

describe("compareDrawings", () => {
  test("names each element added, removed, changed, and reordered by id, changed ones first", () => {
    const old = drawing([box("kept"), box("moved"), box("gone"), box("stacked", { index: "a1" })])
    const next = drawing([box("new"), box("kept"), box("moved", { x: 40 }), box("stacked", { index: "a5" })])
    const { changes, counts } = compareDrawings(old, next)
    expect(changes.map(({ id, kind }) => [kind, id])).toEqual([["changed", "moved"], ["added", "new"], ["removed", "gone"], ["reordered", "stacked"]])
    expect(counts).toEqual({ changed: 1, added: 1, removed: 1, reordered: 1 })
    expect(countsText(counts)).toBe("1 changed, 1 added, 1 removed, 1 reordered")
  })

  test("fields every save rewrites change nothing, and neither does a new version alone", () => {
    expect(compareDrawings(drawing([box("a")]), drawing([box("a", { seed: 9, version: 7, versionNonce: 5, updated: 3 })])).changes).toEqual([])
  })

  test("an element deleted on a side counts as removed or added there, and one deleted on both as nothing", () => {
    const { changes } = compareDrawings(
      drawing([box("removed"), box("back", { isDeleted: true }), box("both", { isDeleted: true })]),
      drawing([box("removed", { isDeleted: true }), box("back"), box("both", { isDeleted: true })])
    )
    expect(changes.map(({ id, kind }) => [kind, id])).toEqual([["added", "back"], ["removed", "removed"]])
  })

  test("an absent side makes every element of the other added or removed", () => {
    expect(compareDrawings(null, drawing([box("a")])).counts.added).toBe(1)
    expect(compareDrawings(drawing([box("a")]), null).counts.removed).toBe(1)
  })

  test("of elements sharing an id, the first counts, as restore keeps it", () => {
    expect(compareDrawings(drawing([box("a")]), drawing([box("a"), box("a", { x: 99 })])).changes).toEqual([])
  })

  test.each<[string, object, object, Detail[]]>([
    ["text", { type: "text", text: "Sign in", originalText: "Sign in" }, { type: "text", text: "Log in", originalText: "Log in" }, [{ aspect: "text", old: "Sign in", new: "Log in" }]],
    ["frame name", { type: "frame", name: "1 Intro" }, { type: "frame", name: "1 Start" }, [{ aspect: "text", old: "1 Intro", new: "1 Start" }]],
    ["stroke", { strokeColor: "#1e1e1e" }, { strokeColor: "#e03131" }, [{ aspect: "style", field: "stroke colour", old: "#1e1e1e", new: "#e03131" }]],
    ["fill", { backgroundColor: "transparent" }, { backgroundColor: "#ffec99", fillStyle: "solid" }, [{ aspect: "style", field: "fill colour", old: "transparent", new: "#ffec99" }, { aspect: "style", field: "fill style", old: "none", new: "solid" }]],
    ["corners", { roundness: null }, { roundness: { type: 3 } }, [{ aspect: "style", field: "corners", old: "sharp", new: "round" }]],
    ["move", { x: 10, y: 20 }, { x: 50, y: 15 }, [{ aspect: "move", dx: 40, dy: -5 }]],
    ["resize", { width: 10 }, { width: 30 }, [{ aspect: "resize", old: { width: 10, height: 10 }, new: { width: 30, height: 10 } }]],
    ["reshape", { type: "line", points: [[0, 0], [10, 10]] }, { type: "line", points: [[0, 10], [10, 0]] }, [{ aspect: "reshape" }]],
    ["rotation", { angle: 0 }, { angle: Math.PI / 2 }, [{ aspect: "rotation", degrees: 90 }]],
    ["rotation past a half turn", { angle: 0.1 }, { angle: 2 * Math.PI - 0.1 }, [{ aspect: "rotation", degrees: -11 }]],
    ["arrow ends", { type: "arrow", startBinding: { elementId: "a" }, endBinding: null }, { type: "arrow", startBinding: { elementId: "b" }, endBinding: { elementId: "c" } }, [{ aspect: "binding", fields: ["start", "end"] }]],
    ["bound elements", { boundElements: [{ id: "x", type: "arrow" }] }, { boundElements: [] }, [{ aspect: "binding", fields: ["bound elements"] }]],
    ["frame membership", { frameId: null }, { frameId: "f" }, [{ aspect: "frame", old: null, new: "f" }]],
    ["image file", { type: "image", fileId: "one" }, { type: "image", fileId: "two" }, [{ aspect: "image" }]],
    ["other fields", { link: null, locked: false }, { link: "https://example.com", locked: true }, [{ aspect: "other", fields: ["link", "locked"], more: 0 }]],
    ["order with another change", { index: "a0", x: 0 }, { index: "a9", x: 5 }, [{ aspect: "move", dx: 5, dy: 0 }, { aspect: "order" }]],
  ])("names a change of %s", (_name, old, next, expected) => {
    expect(details(box("e", old), box("e", next))).toEqual(expected)
  })

  test("a changed element names its label's text, and a removed one keeps its area on the old side", () => {
    const label = { id: "label", type: "text", text: "Login", originalText: "Login", containerId: "card", x: 0, y: 0, width: 5, height: 5 }
    const { changes } = compareDrawings(drawing([box("card", { x: 100, y: 50, width: 20, height: 10 }), label]), drawing([label]))
    expect(changes).toEqual([{ id: "card", kind: "removed", type: "rectangle", label: "Login", details: [], old: { x: 100, y: 50, width: 20, height: 10 }, new: null }])
  })

  test("an area covers the element turned by its angle", () => {
    const [{ new: area }] = compareDrawings(null, drawing([box("e", { width: 20, height: 10, angle: Math.PI / 2 })])).changes
    const expected = { x: 5, y: -5, width: 10, height: 20 }
    for (const [field, value] of Object.entries(expected)) expect(area![field as keyof typeof expected]).toBeCloseTo(value)
  })

  test("lists the first changes and counts every one", () => {
    const many = Array.from({ length: MAX_LISTED_CHANGES + 3 }, (_, index) => box(`e${index}`))
    const { changes, counts } = compareDrawings(null, drawing(many))
    expect(changes).toHaveLength(MAX_LISTED_CHANGES)
    expect(counts.added).toBe(MAX_LISTED_CHANGES + 3)
  })

  test("names the canvas colour when it changed", () => {
    expect(compareDrawings(drawing([], "#ffffff"), drawing([], "#000000")).background).toEqual({ old: "#ffffff", new: "#000000" })
    expect(compareDrawings(drawing([]), drawing([])).background).toBeNull()
  })

  test("caps untrusted text it names", () => {
    const long = "x".repeat(500)
    const [change] = compareDrawings(null, drawing([box(long, { type: "text", text: long })])).changes
    expect(change.id.length).toBeLessThan(long.length)
    expect(change.label!.length).toBeLessThan(long.length)
  })
})

test.each(["{", "[]", '{"type":"excalidraw"}', '{"elements":{}}'])("%s is not a drawing", (text) => {
  expect(() => parsedDrawing(text)).toThrow(NOT_DRAWING)
})

test("unionFrame holds every frame given", () => {
  expect(unionFrame([{ x: 0, y: 10, width: 10, height: 10 }, null, { x: -5, y: 0, width: 5, height: 5 }])).toEqual({ x: -5, y: 0, width: 15, height: 20 })
  expect(unionFrame([null, null])).toBeNull()
})

test.each<[Detail, string]>([
  [{ aspect: "text", old: "a", new: "b" }, 'text "a" → "b"'],
  [{ aspect: "move", dx: 40, dy: -5.4 }, "moved +40, -5"],
  [{ aspect: "resize", old: { width: 10, height: 10 }, new: { width: 1200, height: 10 } }, "resized 10 × 10 → 1,200 × 10"],
  [{ aspect: "rotation", degrees: 90 }, "rotated +90°"],
  [{ aspect: "binding", fields: ["start", "end"] }, "start, end binding changed"],
  [{ aspect: "other", fields: ["link"], more: 2 }, "link and 2 more changed"],
])("detailText reads %p as %p", (detail, text) => {
  expect(detailText(detail)).toBe(text)
})

/** The cases the Rust summary reads too, so the two compares cannot drift. */
const SHARED = JSON.parse(readFileSync(new URL("../../../../../caudra-agent/src/media_diff/testdata/drawing-compare.json", import.meta.url), "utf8")) as { name: string; old: unknown; new: unknown; expected: unknown }[]
const side = (document: unknown) => (document === null ? null : parsedDrawing(JSON.stringify(document)))

describe("shared vectors", () => {
  test.each(SHARED.map((vector) => [vector.name, vector] as const))("%s", (_, vector) => {
    const { changes, counts, background } = compareDrawings(side(vector.old), side(vector.new))
    expect({ changes: changes.map(({ old: _old, new: _new, ...change }) => change), counts, background }).toEqual(vector.expected as never)
  })
})
