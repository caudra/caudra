import { expect, test } from "bun:test"

import { matches, steps, story } from "@/test/story"

type Msg = { type: "Clicked" } | { type: "Fetched"; value: number } | { type: "WorldChanged" }
type Effect = { type: "Fetch"; id: number } | { type: "Log"; text: string }
type Model = { count: number; seen: number }
type World = { step: number }

function update(model: Model, msg: Msg, world: World): { model: Model; effects: Effect[] } {
  switch (msg.type) {
    case "Clicked":
      return { model: { ...model, count: model.count + world.step }, effects: [{ type: "Fetch", id: model.count }] }
    case "Fetched":
      return { model: { ...model, seen: msg.value }, effects: [{ type: "Log", text: `fetched ${msg.value}` }] }
    case "WorldChanged":
      return { model, effects: [{ type: "Log", text: `step ${world.step}` }] }
  }
}

const { message, model, world, effects } = steps<Model, Msg, World, Effect>()
const setup = { update, worldChanged: { type: "WorldChanged" } as const }
const given = { model: { count: 0, seen: -1 }, world: { step: 1 } }

test("a story follows messages, worlds, and resolved effects to its last model", () => {
  const last = story(
    setup,
    given,
    message({ type: "Clicked" }),
    model((current) => expect(current.count).toBe(1)),
    effects.resolve("Fetch", ({ id }) => ({ type: "Fetched", value: id + 10 })),
    effects.expectExact([{ type: "Log", text: "fetched 10" }]),
    world({ step: 5 }),
    effects.expect("Log", { text: "step 5" }),
    message({ type: "Clicked" }),
    effects.expect("Fetch", { id: 1 })
  )
  expect(last).toEqual({ count: 6, seen: 10 })
})

test.each([
  ["an effect left unaccounted for", [message({ type: "Clicked" })], /left unaccounted for: .*Fetch/],
  ["an exact list that differs", [message({ type: "Clicked" }), effects.expectExact([{ type: "Fetch", id: 9 }])], /toEqual/],
  ["an expected effect that never came", [effects.expect("Fetch")], /No pending Fetch effect/],
  ["an effect that holds other fields", [message({ type: "Clicked" }), effects.expect("Fetch", { id: 3 })], /No pending Fetch effect matches/],
  ["an effect expected absent", [message({ type: "Clicked" }), effects.expectNo("Fetch")], /Expected no Fetch effect/],
  ["effects where none were expected", [message({ type: "Clicked" }), effects.none()], /Expected no effects/],
  ["a model check that fails", [model((current) => expect(current.count).toBe(1))], /toBe/],
] as const)("a story fails on %s", (_, failing, reason) => {
  expect(() => story(setup, given, ...failing)).toThrow(reason)
})

test("ignoring effects lets a story end with them pending", () => {
  expect(() => story(setup, given, message({ type: "Clicked" }), message({ type: "Clicked" }), effects.ignore("Fetch"))).not.toThrow()
  expect(() => story(setup, given, message({ type: "Clicked" }), world({ step: 2 }), effects.ignore())).not.toThrow()
})

test.each([
  [{ a: 1, b: { c: [1, 2] } }, { b: { c: [1, 2] } }, true],
  [{ a: 1, b: { c: [1, 2] } }, { b: { c: [1] } }, false],
  [{ a: null }, { a: undefined }, false],
  [{ a: "x" }, {}, true],
] as const)("matches(%j, %j) is %p", (actual, partial, expected) => {
  expect(matches(actual, partial)).toBe(expected)
})
