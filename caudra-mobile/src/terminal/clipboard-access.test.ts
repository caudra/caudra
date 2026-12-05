import { expect, spyOn, test } from "bun:test"

import type { TokenStorage } from "@/store"
import { chooseClipboardAccess, CLIPBOARD_ACCESS_KEY, clipboardAccess, DEFAULT_CLIPBOARD_ACCESS } from "~/terminal/clipboard-access"

function memoryStorage(): TokenStorage {
  const items = new Map<string, string>()
  return {
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
  }
}

test("programs may ask to copy and never read until the person chooses otherwise", () => {
  expect(clipboardAccess(memoryStorage())).toEqual({ write: "ask", read: "never" })
})

test("a choice stays with its own server's storage and leaves the other choice as it was", () => {
  const server = memoryStorage()
  const other = memoryStorage()
  chooseClipboardAccess(server, "read", "ask")
  chooseClipboardAccess(server, "write", "always")
  expect(clipboardAccess(server)).toEqual({ write: "always", read: "ask" })
  expect(clipboardAccess(other)).toEqual(DEFAULT_CLIPBOARD_ACCESS)
})

test.each([
  ["unreadable choices", "{", DEFAULT_CLIPBOARD_ACCESS, true],
  ["an unknown choice", JSON.stringify({ write: "sometimes" }), DEFAULT_CLIPBOARD_ACCESS, true],
  ["choices kept before one was added", JSON.stringify({ write: "never" }), { write: "never", read: "never" }, false],
])("%s read over the defaults", (_, stored, access, invalid) => {
  using warning = spyOn(console, "warn").mockImplementation(() => {})
  const storage = memoryStorage()
  storage.setItem(CLIPBOARD_ACCESS_KEY, stored)
  expect(clipboardAccess(storage)).toEqual(access)
  expect(warning.mock.calls).toEqual(invalid ? [["Caudra could not read the terminal clipboard choices", expect.any(Error)]] : [])
})
