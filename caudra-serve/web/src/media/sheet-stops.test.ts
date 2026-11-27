import { expect, test } from "bun:test"

import { ENGINE_NOTE_KEY, ENGINE_STOP_MS, ENGINE_STOPS_KEY, forgetStop, hold, MAX_ENGINE_STOPS, release, rememberStop, settle, stoppedBefore } from "./sheet-stops"

const FILE = "self\n/project/budget.xlsx"
const HASH = "a".repeat(64)
const CHANGED = "b".repeat(64)
const NOW = 1_764_000_000_000

const VIEW = "view"
/** The key of a note another page wrote, as one whose renderer ended while its view held a workbook. */
const LEFT = `${ENGINE_NOTE_KEY}other-page:view`
const NOTE = JSON.stringify({ file: FILE, hash: HASH, at: NOW })

/** Other pages that claim the notes of `keys`, and the keys each question asked for. */
function pages(...keys: string[]) {
  const asked: string[][] = []
  const ask = async (asking: string[]) => {
    asked.push(asking)
    return new Set(asking.filter((key) => keys.includes(key)))
  }
  return { asked, ask }
}

/** A page's storage, which `full` makes refuse every write as a full one does. */
function storage(full = false): Storage {
  const items = new Map<string, string>()
  return {
    get length() {
      return items.size
    },
    key: (index: number) => [...items.keys()][index] ?? null,
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => {
      if (full) throw new DOMException("full", "QuotaExceededError")
      items.set(key, value)
    },
    removeItem: (key: string) => items.delete(key),
  } as unknown as Storage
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

test("a note no other page claims stops its version alone until a person opens it anyway", async () => {
  const page = storage()
  page.setItem(LEFT, NOTE)
  const { asked, ask } = pages()

  await settle(page, NOW, ask)
  expect([stoppedBefore(FILE, HASH, page, NOW), stoppedBefore(FILE, CHANGED, page, NOW), page.getItem(LEFT), asked]).toEqual([true, false, null, [[LEFT]]])
  forgetStop(FILE, HASH, page, NOW)
  expect(stoppedBefore(FILE, HASH, page, NOW)).toBe(false)
})

test("a note another page claims stays and stops nothing", async () => {
  const page = storage()
  page.setItem(LEFT, NOTE)

  await settle(page, NOW, pages(LEFT).ask)
  expect([stoppedBefore(FILE, HASH, page, NOW), page.getItem(LEFT)]).toEqual([false, NOTE])
})

test("the page's own notes stop nothing, and a released one leaves storage", async () => {
  const page = storage()
  const { asked, ask } = pages()
  hold(VIEW, FILE, HASH, page, NOW)

  await settle(page, NOW, ask)
  expect([stoppedBefore(FILE, HASH, page, NOW), page.length, asked]).toEqual([false, 1, []])
  release(VIEW, page)
  expect(page.length).toBe(0)
})

test("a note the page did not write is taken away and asked for of no page", async () => {
  const page = storage()
  page.setItem(LEFT, "{not json")
  const { asked, ask } = pages()

  await settle(page, NOW, ask)
  expect([page.getItem(LEFT), asked]).toEqual([null, []])
})

test("the page takes its notes out of storage as it goes, and writes them back when it comes back", () => {
  hold(VIEW, FILE, HASH)
  const kept = () => Object.keys(localStorage).filter((key) => key.startsWith(ENGINE_NOTE_KEY))
  const [key] = kept()

  window.dispatchEvent(Object.assign(new Event("pagehide"), { persisted: true }))
  expect(kept()).toEqual([])
  window.dispatchEvent(Object.assign(new Event("pageshow"), { persisted: true }))
  expect(kept()).toEqual([key])
  release(VIEW)
  expect(kept()).toEqual([])
})
