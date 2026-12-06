import { expect, test } from "bun:test"

import { colorSlots } from "@/usage/colors"

const SLOTS = 7
const KEYS = ["anthropic", "openai", "xai", "zai", "google", "copilot", "ninfer"]

test("the same keys get the same slots whatever their order", () => {
  expect(colorSlots([...KEYS].reverse(), SLOTS)).toEqual(colorSlots(KEYS, SLOTS))
})

test("keys no more than the slots each get their own slot", () => {
  expect(new Set(colorSlots(KEYS, SLOTS).values()).size).toBe(KEYS.length)
})

test("a key keeps its slot among any keys that want other slots", () => {
  const alone = new Map(KEYS.map((key) => [key, colorSlots([key], SLOTS).get(key)]))
  const all = colorSlots(KEYS, SLOTS)
  for (const key of KEYS) {
    const contended = KEYS.some((other) => other !== key && alone.get(other) === alone.get(key))
    if (!contended) expect(all.get(key)).toBe(alone.get(key)!)
    for (const other of KEYS) if (alone.get(other) !== alone.get(key)) expect(colorSlots([key, other], SLOTS).get(key)).toBe(alone.get(key)!)
  }
})

test("more keys than slots still each get a slot", () => {
  const many = Array.from({ length: SLOTS * 3 }, (_, index) => `key-${index}`)
  const slots = colorSlots(many, SLOTS)
  expect(slots.size).toBe(many.length)
  for (const slot of slots.values()) expect(slot).toBeLessThan(SLOTS)
})
