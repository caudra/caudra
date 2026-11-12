import { expect, test } from "bun:test"

import { dragScrollTop, layout, lineAt, MIN_SLIDER_HEIGHT, pixelViewport, rowMap, type FoldedLines, type Layout, type Viewport } from "./minimap-layout"

const MAP_HEIGHT = 600
const CLIENT_HEIGHT = 500
const SHORT: Omit<Viewport, "firstLine" | "lastLine" | "scrollTop"> = { lineCount: 100, scrollHeight: 2000, clientHeight: CLIENT_HEIGHT, mapHeight: MAP_HEIGHT }
const LONG: Omit<Viewport, "firstLine" | "lastLine" | "scrollTop"> = { lineCount: 1000, scrollHeight: 20000, clientHeight: CLIENT_HEIGHT, mapHeight: MAP_HEIGHT }

test.each<[string, Viewport, Layout]>([
  ["a short file at its top", { ...SHORT, firstLine: 0, lastLine: 25, scrollTop: 0 },
    { mapOffset: 0, sliderTop: 0, sliderHeight: 50, firstRow: 0, lastRow: 100, ratio: 150 / 1500, maxScroll: 1500 }],
  ["a short file at its bottom", { ...SHORT, firstLine: 75, lastLine: 100, scrollTop: 1500 },
    { mapOffset: 0, sliderTop: 150, sliderHeight: 50, firstRow: 0, lastRow: 100, ratio: 150 / 1500, maxScroll: 1500 }],
  ["a long file at its top", { ...LONG, firstLine: 0, lastLine: 25, scrollTop: 0 },
    { mapOffset: 0, sliderTop: 0, sliderHeight: 50, firstRow: 0, lastRow: 300, ratio: 550 / 19500, maxScroll: 19500 }],
  ["a long file halfway down", { ...LONG, firstLine: 487.5, lastLine: 512.5, scrollTop: 9750 },
    { mapOffset: 700, sliderTop: 275, sliderHeight: 50, firstRow: 350, lastRow: 650, ratio: 550 / 19500, maxScroll: 19500 }],
  ["a long file at its bottom", { ...LONG, firstLine: 975, lastLine: 1000, scrollTop: 19500 },
    { mapOffset: 1400, sliderTop: 550, sliderHeight: 50, firstRow: 700, lastRow: 1000, ratio: 550 / 19500, maxScroll: 19500 }],
  ["wrapped lines that fill the editor", { ...SHORT, scrollHeight: 5000, firstLine: 10.25, lastLine: 12.5, scrollTop: 1000 },
    { mapOffset: 0, sliderTop: 20.5, sliderHeight: MIN_SLIDER_HEIGHT, firstRow: 0, lastRow: 100, ratio: (200 - MIN_SLIDER_HEIGHT) / 4500, maxScroll: 4500 }],
  ["a file that fits the editor", { ...SHORT, lineCount: 10, scrollHeight: 300, firstLine: 0, lastLine: 10, scrollTop: 0 },
    { mapOffset: 0, sliderTop: 0, sliderHeight: 20, firstRow: 0, lastRow: 10, ratio: 0, maxScroll: 0 }],
])("the minimap lays out %s", (_, viewport, expected) => {
  expect(layout(viewport)).toEqual(expected)
})

test.each<[string, Viewport, number, number]>([
  ["the top row of a scrolled minimap", { ...LONG, firstLine: 487.5, lastLine: 512.5, scrollTop: 9750 }, 0, 351],
  ["the bottom row of a scrolled minimap", { ...LONG, firstLine: 487.5, lastLine: 512.5, scrollTop: 9750 }, MAP_HEIGHT - 1, 650],
  ["the space below a short file", { ...SHORT, firstLine: 0, lastLine: 25, scrollTop: 0 }, MAP_HEIGHT - 10, 100],
  ["a point above the minimap", { ...SHORT, firstLine: 0, lastLine: 25, scrollTop: 0 }, -5, 1],
])("a click on %s picks its line", (_, viewport, y, line) => {
  expect(lineAt(y, layout(viewport), viewport.lineCount)).toBe(line)
})

test.each<[string, Parameters<typeof pixelViewport>[0], number, Omit<Viewport, "mapHeight">]>([
  ["content at its top", { scrollTop: 0, scrollHeight: 2000, clientHeight: CLIENT_HEIGHT }, 20,
    { lineCount: 100, firstLine: 0, lastLine: 25, scrollTop: 0, scrollHeight: 2000, clientHeight: CLIENT_HEIGHT }],
  ["content scrolled part of a row", { scrollTop: 30, scrollHeight: 2010, clientHeight: CLIENT_HEIGHT }, 20,
    { lineCount: 101, firstLine: 1.5, lastLine: 26.5, scrollTop: 30, scrollHeight: 2010, clientHeight: CLIENT_HEIGHT }],
])("a scroller's pixels become rows for %s", (_, scroll, lineHeight, expected) => {
  expect(pixelViewport(scroll, lineHeight)).toEqual(expected)
})

const FOLD_LINES = 20
const FOLDS: Record<string, FoldedLines[]> = {
  none: [],
  one: [{ first: 3, last: 6 }],
  two: [{ first: 3, last: 6 }, { first: 10, last: 12 }],
  nested: [{ first: 3, last: 15 }, { first: 5, last: 8 }],
  adjacent: [{ first: 3, last: 6 }, { first: 6, last: 9 }],
  overlapping: [{ first: 3, last: 6 }, { first: 5, last: 9 }],
}

test.each<[string, FoldedLines[], number, number[]]>([
  ["no folds keep a row per line", FOLDS.none, FOLD_LINES, [0, 1, 2, 3, 4, 5, 6]],
  ["a fold merges its lines into its header's row", FOLDS.one, FOLD_LINES - 3, [0, 1, 2, 2, 2, 2, 3]],
  ["a second fold skips its lines after the first's", FOLDS.two, FOLD_LINES - 5, [0, 1, 2, 2, 2, 2, 3, 4, 5, 6, 6, 6, 7]],
  ["a fold inside a folded one adds nothing", FOLDS.nested, FOLD_LINES - 12, [0, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3]],
  ["a fold starting on a folded line joins its row", FOLDS.adjacent, FOLD_LINES - 6, [0, 1, 2, 2, 2, 2, 2, 2, 2, 3]],
  ["overlapping folds hide their union", FOLDS.overlapping, FOLD_LINES - 6, [0, 1, 2, 2, 2, 2, 2, 2, 2, 3]],
])("the row map: %s", (_, folds, rows, rowOfLine) => {
  const map = rowMap(FOLD_LINES, folds)
  expect(map.rows).toBe(rows)
  expect(rowOfLine.map((_, line) => map.row(line))).toEqual(rowOfLine)
})

test.each(Object.entries(FOLDS))("each row maps back to the first line shown in it: %s folds", (_, folds) => {
  const map = rowMap(FOLD_LINES, folds)
  for (let row = 0; row < map.rows; row++) {
    const line = map.line(row)
    expect(map.row(line)).toBe(row)
    if (line > 0) expect(map.row(line - 1)).toBe(row - 1)
  }
})

test.each<[string, number, number, number, number]>([
  ["past the top stops at the top", 100, -50, 0.1, 0],
  ["past the bottom stops at the bottom", 1400, 50, 0.1, 1500],
  ["scales the slider's move", 500, 10, 0.1, 600],
  ["leaves a file that cannot scroll", 0, 40, 0, 0],
])("dragging the slider %s", (_, start, delta, ratio, scrollTop) => {
  expect(dragScrollTop(start, delta, { ratio, maxScroll: 1500 })).toBe(scrollTop)
})
