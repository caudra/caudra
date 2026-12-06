import { expect, test } from "bun:test"

import { colorSlots, PALETTE_SIZE } from "@/usage/colors"

const MODELS = ["anthropic/opus", "openai/gpt", "xai/grok", "zai/glm", "google/gemini", "copilot/kimi", "ninfer/qwen"]
const PROVIDERS = ["anthropic", "openai", "google", "copilot", "xai", "zai", "decision"]

const slotsOf = (keys: string[], dimension: "model" | "provider" = "model") => colorSlots(dimension, keys)

test("the same keys get the same slots whatever their order", () => {
  expect(slotsOf([...MODELS].reverse())).toEqual(slotsOf(MODELS))
})

test("keys on screen each get their own slot from the palette", () => {
  const slots = [...slotsOf(MODELS).values()]
  expect(new Set(slots).size).toBe(MODELS.length)
  for (const slot of slots) expect(slot).toBeLessThan(PALETTE_SIZE)
})

test("a key keeps its slot beside any key that wants another one", () => {
  const alone = new Map(MODELS.map((key) => [key, slotsOf([key]).get(key)!]))
  for (const key of MODELS) for (const other of MODELS) if (alone.get(other) !== alone.get(key)) expect(slotsOf([key, other]).get(key)).toBe(alone.get(key)!)
})

test("when two keys want one slot, the key earlier by name keeps it and the other takes the next free one", () => {
  const wanted = (key: string) => slotsOf([key]).get(key)!
  const names = Array.from({ length: 200 }, (_, index) => `model-${index}`)
  const [first, second] = names.filter((key) => wanted(key) === wanted(names[0]!)).sort()
  const slots = slotsOf([second!, first!])
  expect(slots.get(first!)).toBe(wanted(first!))
  expect(slots.get(second!)).toBe((wanted(first!) + 1) % PALETTE_SIZE)
})

test("providers keep their fixed slots whichever others are on screen", () => {
  const all = slotsOf(PROVIDERS, "provider")
  for (const provider of PROVIDERS) expect(slotsOf([provider], "provider").get(provider)).toBe(all.get(provider)!)
  expect(new Set(all.values()).size).toBe(PROVIDERS.length)
})

test("a provider without a fixed slot never takes a fixed provider's slot", () => {
  const fixed = new Set(slotsOf(PROVIDERS, "provider").values())
  for (const custom of ["ninfer", "ninfer-4090", "my-gateway"]) expect(fixed.has(slotsOf([custom], "provider").get(custom)!)).toBe(false)
})

test("token types and purposes keep their fixed slots", () => {
  expect(colorSlots("token_type", ["output", "input"])).toEqual(colorSlots("token_type", ["input", "output"]))
  expect(colorSlots("purpose", ["chat", "decision", "memory"]).get("chat")).toBe(colorSlots("purpose", ["chat"]).get("chat")!)
})

test("more keys than colours still each get a slot", () => {
  const many = Array.from({ length: PALETTE_SIZE * 2 }, (_, index) => `key-${index}`)
  const slots = slotsOf(many)
  expect(slots.size).toBe(many.length)
  for (const slot of slots.values()) expect(slot).toBeLessThan(PALETTE_SIZE)
})
