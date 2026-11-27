import { expect, test } from "bun:test"

import { ENGINE_STOP_MS, ENGINE_STOPS_KEY, forgetStop, MAX_ENGINE_STOPS, rememberStop, stoppedBefore } from "./sheet-stops"

const FILE = "self\n/project/budget.xlsx"
const HASH = "a".repeat(64)
const CHANGED = "b".repeat(64)
const NOW = 1_764_000_000_000

/** A page's storage, which `full` makes refuse every write as a full one does. */
function storage(full = false): Storage {
  const items = new Map<string, string>()
  return {
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => {
      if (full) throw new DOMException("full", "QuotaExceededError")
      items.set(key, value)
    },
  } as Storage
}

test("a version that stopped an engine is remembered until a person opens it anyway, and another version of the file is not", () => {
  const page = storage()
  rememberStop(FILE, HASH, page, NOW)

  expect([stoppedBefore(FILE, HASH, page, NOW), stoppedBefore(FILE, CHANGED, page, NOW), stoppedBefore("other.xlsx", HASH, page, NOW)]).toEqual([true, false, false])
  forgetStop(FILE, HASH, page, NOW)
  expect(stoppedBefore(FILE, HASH, page, NOW)).toBe(false)
})

test("the page forgets a stop once it is older than the time it keeps them", () => {
  const page = storage()
  rememberStop(FILE, HASH, page, NOW)

  expect(stoppedBefore(FILE, HASH, page, NOW + ENGINE_STOP_MS - 1)).toBe(true)
  expect(stoppedBefore(FILE, HASH, page, NOW + ENGINE_STOP_MS)).toBe(false)
})

test("the page keeps the latest stops up to the most it remembers", () => {
  const page = storage()
  for (let index = 0; index <= MAX_ENGINE_STOPS; index++) rememberStop(`${index}.xlsx`, HASH, page, NOW + index)

  expect([stoppedBefore("0.xlsx", HASH, page, NOW + MAX_ENGINE_STOPS), stoppedBefore("1.xlsx", HASH, page, NOW + MAX_ENGINE_STOPS)]).toEqual([false, true])
  expect(JSON.parse(page.getItem(ENGINE_STOPS_KEY)!)).toHaveLength(MAX_ENGINE_STOPS)
})

test.each([
  ["text the page did not write", "{not json"],
  ["entries of another shape", JSON.stringify([{ file: FILE, hash: HASH }, "x"])],
])("storage holding %s remembers no stop", (_case, text) => {
  const page = storage()
  page.setItem(ENGINE_STOPS_KEY, text)

  expect(stoppedBefore(FILE, HASH, page, NOW)).toBe(false)
  rememberStop(FILE, HASH, page, NOW)
  expect(stoppedBefore(FILE, HASH, page, NOW)).toBe(true)
})

test("storage that takes no writes leaves the page opening the workbook", () => {
  const page = storage(true)

  expect(() => rememberStop(FILE, HASH, page, NOW)).not.toThrow()
  expect(stoppedBefore(FILE, HASH, page, NOW)).toBe(false)
})
