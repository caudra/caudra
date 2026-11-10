import { expect, test } from "bun:test"

import { COLUMNS_KEY, DEFAULT_COLUMNS, gridTemplate, handleSide, MIN_WIDTH, readColumns, resizeColumn, toggleColumn, visibleColumns, writeColumns, type ColumnSettings } from "./columns"

const GRAPH_WIDTH = 55

function memory(): Pick<Storage, "getItem" | "setItem"> {
  const items = new Map<string, string>()
  return { getItem: key => items.get(key) ?? null, setItem: (key, value) => { items.set(key, value) } }
}

test("settings round-trip through storage", () => {
  const storage = memory()
  const settings: ColumnSettings = { widths: { author: 200 }, hidden: ["commit"] }
  writeColumns(storage, settings)
  expect(readColumns(storage)).toEqual(settings)
})

test.each([["not json"], [JSON.stringify({ widths: { author: 1 }, hidden: [] })], [JSON.stringify({ widths: {}, hidden: ["graph", "message", "author", "date", "commit"] })], [JSON.stringify({ widths: {}, hidden: ["nope"] })]])("stored %p falls back to the defaults", stored => {
  const storage = memory()
  storage.setItem(COLUMNS_KEY, stored)
  expect(readColumns(storage)).toBe(DEFAULT_COLUMNS)
})

test("the last column shown cannot be hidden", () => {
  let settings = DEFAULT_COLUMNS
  for (const id of ["graph", "message", "author", "date", "commit"] as const) settings = toggleColumn(settings, id)
  expect(visibleColumns(settings)).toEqual(["commit"])
  expect(visibleColumns(toggleColumn(settings, "message"))).toEqual(["message", "commit"])
})

test("a column never narrows past the minimum", () => {
  expect(resizeColumn(DEFAULT_COLUMNS, "author", 3).widths.author).toBe(MIN_WIDTH)
  expect(resizeColumn(DEFAULT_COLUMNS, "author", 150.6).widths.author).toBe(151)
})

test("the message takes the room left, and handles face it", () => {
  expect(gridTemplate(DEFAULT_COLUMNS, GRAPH_WIDTH)).toBe(`minmax(32px, ${GRAPH_WIDTH}px) minmax(120px, 1fr) minmax(32px, 120px) minmax(32px, 110px) minmax(32px, 72px)`)
  const visible = visibleColumns(DEFAULT_COLUMNS)
  expect(visible.map(id => handleSide(visible, id))).toEqual(["right", null, "left", "left", "left"])
})

test("without the message, the last column shown takes the room left", () => {
  const settings = toggleColumn(resizeColumn(DEFAULT_COLUMNS, "graph", 80), "message")
  expect(gridTemplate(settings, GRAPH_WIDTH)).toBe("minmax(32px, 80px) minmax(32px, 120px) minmax(32px, 110px) minmax(120px, 1fr)")
})
