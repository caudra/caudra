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
const FULL = "full"
const QUOTA_EXCEEDED = "QuotaExceededError"
const BLOCKED = "blocked"
const SECURITY_ERROR = "SecurityError"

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
function storage(full = false): Storage & { full: boolean } {
  const items = new Map<string, string>()
  const page = {
    full,
    get length() {
      return items.size
    },
    key: (index: number) => [...items.keys()][index] ?? null,
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => {
      if (page.full) throw new DOMException(FULL, QUOTA_EXCEEDED)
      items.set(key, value)
    },
    removeItem: (key: string) => items.delete(key),
  }
  return page as unknown as Storage & { full: boolean }
}

/** Has the page's storage throw as a browser that blocks it does, until the function this answers
 * runs. */
function blockStorage(): () => void {
  const own = Object.getOwnPropertyDescriptor(window, "localStorage")!
  Object.defineProperty(window, "localStorage", {
    configurable: true,
    get: () => {
      throw new DOMException(BLOCKED, SECURITY_ERROR)
    },
  })
  return () => Object.defineProperty(window, "localStorage", own)
}

/** Whether page storage took each note, oldest first, and whom to tell. */
function heard() {
  const taken: boolean[] = []
  return { taken, noted: (took: boolean) => void taken.push(took) }
}

/** Hears nothing of whether storage took a note. */
const ignored = () => {}

/** This page's notes in the page's storage. */
const kept = () => Object.keys(localStorage).filter((key) => key.startsWith(ENGINE_NOTE_KEY))

test("a page without BroadcastChannel still takes its notes out of storage as it goes", () => {
  const channel = globalThis.BroadcastChannel
  Reflect.deleteProperty(globalThis, "BroadcastChannel")
  try {
    hold(VIEW, FILE, HASH, ignored)
    window.dispatchEvent(new Event("pagehide"))
    expect(kept()).toEqual([])
  } finally {
    globalThis.BroadcastChannel = channel
    release(VIEW)
  }
})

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

test("a stop of a time before every stop the page keeps, as a settled note's, is the one it lets go", () => {
  const page = storage()
  for (let index = 0; index < MAX_ENGINE_STOPS; index++) rememberStop(`${index}.xlsx`, HASH, page, NOW + index)
  rememberStop(FILE, HASH, page, NOW + MAX_ENGINE_STOPS, NOW - 1)

  expect([stoppedBefore(FILE, HASH, page, NOW + MAX_ENGINE_STOPS), stoppedBefore("0.xlsx", HASH, page, NOW + MAX_ENGINE_STOPS)]).toEqual([false, true])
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

test("storage that takes no writes leaves the page opening the workbook, and refuses its notes", () => {
  const page = storage(true)

  expect(() => rememberStop(FILE, HASH, page, NOW)).not.toThrow()
  const { taken, noted } = heard()
  hold(VIEW, FILE, HASH, noted, page, NOW)
  hold(VIEW, FILE, HASH, noted, storage(), NOW)
  expect([stoppedBefore(FILE, HASH, page, NOW), taken]).toEqual([false, [false, true]])
  release(VIEW, page)
})

test("a version opened anyway opens on this page though storage takes no write that forgets its stop, until it stops an engine again", () => {
  const page = storage()
  rememberStop(FILE, CHANGED, page, NOW)
  page.full = true

  forgetStop(FILE, CHANGED, page, NOW)
  expect([stoppedBefore(FILE, CHANGED, page, NOW), JSON.parse(page.getItem(ENGINE_STOPS_KEY)!)]).toEqual([false, [{ file: FILE, hash: CHANGED, at: NOW }]])
  rememberStop(FILE, CHANGED, page, NOW)
  expect(stoppedBefore(FILE, CHANGED, page, NOW)).toBe(true)
})

test("a page whose browser blocks page storage opens every workbook and notes none, and nothing it calls throws", async () => {
  const unblock = blockStorage()
  try {
    rememberStop(FILE, HASH)
    forgetStop(FILE, HASH)
    await settle(undefined, NOW, pages().ask)
    const { taken, noted } = heard()
    hold(VIEW, FILE, HASH, noted)
    expect([stoppedBefore(FILE, HASH), taken]).toEqual([false, [false]])
    release(VIEW)
  } finally {
    unblock()
  }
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

test("a version a note no other page claims stops is forgotten as long after the note as any stop", async () => {
  const page = storage()
  const at = NOW - ENGINE_STOP_MS + 1
  page.setItem(LEFT, JSON.stringify({ file: FILE, hash: HASH, at }))

  await settle(page, NOW, pages().ask)
  expect([stoppedBefore(FILE, HASH, page, NOW), stoppedBefore(FILE, HASH, page, NOW + 1)]).toEqual([true, false])
})

test("a note older than the time the page keeps stops is taken away and stops nothing", async () => {
  const page = storage()
  page.setItem(LEFT, JSON.stringify({ file: FILE, hash: HASH, at: NOW - ENGINE_STOP_MS }))

  await settle(page, NOW, pages().ask)
  expect([page.getItem(LEFT), page.getItem(ENGINE_STOPS_KEY)]).toEqual([null, null])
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
  hold(VIEW, FILE, HASH, ignored, page, NOW)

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
  hold(VIEW, FILE, HASH, ignored)
  const [key] = kept()

  window.dispatchEvent(Object.assign(new Event("pagehide"), { persisted: true }))
  expect(kept()).toEqual([])
  window.dispatchEvent(Object.assign(new Event("pageshow"), { persisted: true }))
  expect(kept()).toEqual([key])
  release(VIEW)
  expect(kept()).toEqual([])
})

test("a page the browser froze writes back the notes another page took meanwhile once it runs again", () => {
  hold(VIEW, FILE, HASH, ignored)
  const [key] = kept()
  localStorage.removeItem(key!)

  document.dispatchEvent(new Event("resume"))
  expect(kept()).toEqual([key])
  release(VIEW)
})

test.each([
  ["comes back from the back-forward cache", () => window.dispatchEvent(Object.assign(new Event("pageshow"), { persisted: true }))],
  ["runs again once frozen", () => document.dispatchEvent(new Event("resume"))],
])("the view hears whether storage took its note each time the page %s", (_back, comeBack) => {
  const { taken, noted } = heard()
  hold(VIEW, FILE, HASH, noted)
  window.dispatchEvent(Object.assign(new Event("pagehide"), { persisted: true }))
  const unblock = blockStorage()
  try {
    comeBack()
  } finally {
    unblock()
  }
  comeBack()
  release(VIEW)
  expect(taken).toEqual([true, false, true])
})
