import { expect, test } from "bun:test"

import { shared, sharedBy } from "@/lib/share"

const ROW = { id: "a", title: "First", tags: ["x"] }
const OTHER = { id: "b", title: "Second", tags: [] }

test.each([
  ["an equal object", { ...ROW, tags: [...ROW.tags] }],
  ["an equal array", [structuredClone(ROW), structuredClone(OTHER)]],
])("%s keeps the previous value", (_, next) => {
  const previous = Array.isArray(next) ? [ROW, OTHER] : ROW
  expect(shared(previous, next)).toBe(previous)
})

test("a changed item is new while its unchanged neighbours keep their identity", () => {
  const previous = [ROW, OTHER]
  const next = [structuredClone(ROW), { ...OTHER, title: "Renamed" }]
  const result = shared(previous, next)
  expect(result).not.toBe(previous)
  expect(result[0]).toBe(ROW)
  expect(result[1]).toEqual({ ...OTHER, title: "Renamed" })
})

test("an unchanged nested part keeps its identity inside a changed object", () => {
  const result = shared(ROW, { ...ROW, title: "Renamed", tags: ["x"] })
  expect(result).not.toBe(ROW)
  expect(result.tags).toBe(ROW.tags)
})

test.each([
  ["a key added", { ...ROW, extra: undefined }],
  ["a key removed", { id: "a", title: "First" }],
  ["an item added", [ROW, OTHER, OTHER]],
])("%s makes a new value", (_, next) => {
  const previous = Array.isArray(next) ? [ROW, OTHER] : ROW
  expect(shared(previous, next)).not.toBe(previous)
})

test("rows matched by key keep their identity when a row is added before them", () => {
  const result = sharedBy([ROW, OTHER], [{ id: "c", title: "New", tags: [] }, structuredClone(ROW), structuredClone(OTHER)], (row) => row.id)
  expect(result[1]).toBe(ROW)
  expect(result[2]).toBe(OTHER)
})

test("rows matched by key keep the previous list when nothing changed", () => {
  const previous = [ROW, OTHER]
  expect(sharedBy(previous, [structuredClone(ROW), structuredClone(OTHER)], (row) => row.id)).toBe(previous)
})

test("values other than plain objects and arrays are never merged", () => {
  const previous = new Date(0)
  const next = new Date(0)
  expect(shared(previous, next)).toBe(next)
})
