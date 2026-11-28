import { expect, test } from "bun:test"

import { shownEngine, type StandInModel } from "#web/test/ironcalc"
import { EngineStopped } from "./sheet-faults"
import { ViewEngine } from "./sheet-instance"

const BYTES = new Uint8Array([1])
const LANGUAGE = "en"

/** A view's engine, the times it said it stopped, and a workbook open in it with the model it wraps. */
async function opened() {
  const stops = { count: 0 }
  const engine = await ViewEngine.start(() => stops.count++)
  const model = engine.open(BYTES, LANGUAGE)
  return { engine, stops, model, raw: shownEngine.models.at(-1)! }
}

function trap(model: unknown) {
  ;(model as StandInModel).trapping = true
  expect(() => (model as StandInModel).evaluate()).toThrow(WebAssembly.RuntimeError)
}

test("a fault stops the view's engine once, its models forget their memory, and no call reaches them after", async () => {
  const { engine, stops, model, raw } = await opened()
  const bystander = engine.open(BYTES, LANGUAGE)
  const bystanderRaw = shownEngine.models.at(-1)!
  const freed = shownEngine.freed

  trap(model)

  expect([engine.stopped, stops.count, raw.forgotten, bystanderRaw.forgotten]).toEqual([true, 1, true, true])
  expect(() => bystander.getSelectedView()).toThrow(EngineStopped)
  expect(() => engine.open(BYTES, LANGUAGE)).toThrow(EngineStopped)
  bystander.free()
  expect(shownEngine.freed).toBe(freed)
  expect(stops.count).toBe(1)
})

test("a trap in one view's engine leaves another's running", async () => {
  const trapped = await opened()
  const other = await opened()

  trap(trapped.model)
  ;(other.model as unknown as StandInModel).edit(7)

  expect([trapped.engine.stopped, other.engine.stopped, other.stops.count]).toEqual([true, false, 0])
  expect([...other.model.toBytes()]).toEqual([...BYTES, 7])
})

test("a running engine frees a model once", async () => {
  const { model, raw } = await opened()
  const freed = shownEngine.freed

  model.free()
  model.free()

  expect([shownEngine.freed - freed, raw.forgotten]).toEqual([1, false])
})
