import { expect, test } from "bun:test"

import { deckKey, MAX_PLACES, PLACES_KEY, rememberedPlace, rememberPlace } from "./memory"

const PATH = "deck.excalidraw"

function memory(initial: Record<string, string> = {}) {
  const items = new Map(Object.entries(initial))
  return { getItem: (key: string) => items.get(key) ?? null, setItem: (key: string, value: string) => void items.set(key, value) }
}

test("the page remembers each deck's place apart, and forgets the decks presented longest ago", () => {
  const storage = memory()
  const decks = Array.from({ length: MAX_PLACES + 1 }, (_, index) => deckKey({ type: "file", path: `${index}.excalidraw`, worktreeId: "w" }))
  for (const [index, deck] of decks.entries()) rememberPlace(storage, deck, { id: `f${index}`, slide: index, step: 1 })
  expect(rememberedPlace(storage, decks[0]!)).toBeNull()
  expect(rememberedPlace(storage, decks[1]!)).toEqual({ id: "f1", slide: 1, step: 1 })
  rememberPlace(storage, decks[1]!, { id: "g", slide: 0, step: 0 })
  expect(rememberedPlace(storage, decks[1]!)).toEqual({ id: "g", slide: 0, step: 0 })
  expect(JSON.parse(storage.getItem(PLACES_KEY)!)).toHaveLength(MAX_PLACES)
})

test("a deck is remembered per worktree and node", () => {
  const storage = memory()
  rememberPlace(storage, deckKey({ type: "file", path: PATH, worktreeId: "a" }), { id: "x", slide: 2, step: 0 })
  expect(rememberedPlace(storage, deckKey({ type: "file", path: PATH, worktreeId: "b" }))).toBeNull()
})

test.each(["not json", JSON.stringify({ deck: "x" }), JSON.stringify([{ deck: deckKey({ type: "file", path: PATH }), id: 3, slide: 0, step: 0 }])])("unreadable memory %p remembers nothing", (stored) => {
  expect(rememberedPlace(memory({ [PLACES_KEY]: stored }), deckKey({ type: "file", path: PATH }))).toBeNull()
})
