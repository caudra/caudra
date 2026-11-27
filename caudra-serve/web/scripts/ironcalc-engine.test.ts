import { afterAll, beforeAll, expect, test } from "bun:test"
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import type * as Glue from "@ironcalc/wasm"

import { EngineStopped, fault, sharedEngine } from "../src/media/sheet-faults"
import { engineFactory, engineId, sharedModule } from "./ironcalc-engine"

const GLUE_DIR = resolve(import.meta.dirname, "../node_modules/@ironcalc/wasm")
const GLUE = readFileSync(join(GLUE_DIR, "wasm.js"), "utf8")
const FAULTS = resolve(import.meta.dirname, "../src/media/sheet-faults.ts")
const FAULTS_SPECIFIER = '"#web/media/sheet-faults"'
/** The glue's imports of its snippets, which name them from beside it. */
const SNIPPET_IMPORT = /^(import .*["'])\.\/snippets\//gm
/** A sum long enough to run IronCalc out of wasm stack, which traps or throws a RangeError. */
const TRAPPING = `=${"1+".repeat(20_000)}1`
const [SHEET, ROW, COLUMN] = [0, 1, 1]
const LANGUAGE = "en"
const TIMEZONE = "UTC"

type Engine = typeof Glue

let dir: string
let engine: () => Engine
let module: WebAssembly.Module

/** Writes `source` as the module `name` in the test's directory, its snippets read from beside the
 * glue, and imports it. */
async function written<Module>(name: string, source: string): Promise<Module> {
  const path = join(dir, name)
  writeFileSync(path, source.replace(SNIPPET_IMPORT, `$1${GLUE_DIR}/snippets/`).replace(FAULTS_SPECIFIER, JSON.stringify(FAULTS)))
  return import(path)
}

/** An engine from the factory, started, with the wasm memory it runs on. */
async function started(): Promise<Engine & { memory: WebAssembly.Memory }> {
  const started = engine()
  const { memory } = await started.default({ module_or_path: module })
  return Object.assign(started, { memory })
}

function sum(glue: Engine, formula: string): string {
  const model = new glue.Model("Book", LANGUAGE, TIMEZONE, LANGUAGE)
  model.setUserInput(SHEET, ROW, COLUMN, formula)
  model.evaluate()
  return model.getFormattedCellValue(SHEET, ROW, COLUMN)
}

beforeAll(async () => {
  dir = mkdtempSync(join(tmpdir(), "ironcalc-engine-"))
  ;({ engine } = await written<{ engine: () => Engine }>("factory.mjs", engineFactory(GLUE)))
  module = await WebAssembly.compile(readFileSync(join(GLUE_DIR, "wasm_bg.wasm")))
})

afterAll(() => rmSync(dir, { recursive: true, force: true }))

test("each engine from the factory runs on its own wasm, so a trap in one leaves another working", async () => {
  const [trapped, other] = [await started(), await started()]
  expect(trapped.memory).not.toBe(other.memory)

  let caught: unknown = null
  try {
    sum(trapped, TRAPPING)
  } catch (error) {
    caught = error
  }

  expect(fault(caught)).toBe(true)
  expect(() => trapped.columnNameFromNumber(3)).toThrow(EngineStopped)
  expect(sum(other, "=2*3")).toBe("6")
  expect(sum(await started(), "=2*3")).toBe("6")
})

test("the shared engine exports what the glue does, and its free functions run through the page's shared engine", async () => {
  const factory = join(dir, "shared-factory.mjs")
  writeFileSync(factory, engineFactory(GLUE).replace(SNIPPET_IMPORT, `$1${GLUE_DIR}/snippets/`).replace(FAULTS_SPECIFIER, JSON.stringify(FAULTS)))
  const shared = await written<Engine>("shared.mjs", sharedModule(GLUE, factory))
  await shared.default({ module_or_path: module })

  expect(Object.keys(shared).sort()).toEqual(Object.keys(engine()).sort())
  expect(shared.columnNameFromNumber(3)).toBe("C")
  expect(sharedEngine.stopped()).toBe(false)
})

test("a glue with an export the factory cannot wrap fails the build", () => {
  expect(() => engineFactory(`${GLUE}\nexport * from "./other.js";\n`)).toThrow("export * from")
  expect(() => engineFactory(GLUE.replace("__wbg_init as default", "__wbg_init"))).toThrow("default")
  expect(() => engineFactory(GLUE.replace("wasm = instance.exports;", "wasm = instance.exports"))).toThrow("instance.exports")
})

test.each([
  ["/web/node_modules/@ironcalc/wasm/wasm.js?engine", true],
  ["/node_modules/@ironcalc/wasm/wasm.js?v=a9a98159&engine", true],
  ["/node_modules/@ironcalc/wasm/wasm.js?v=a9a98159", false],
  ["/node_modules/@ironcalc/wasm/wasm.js", false],
])("the id %s asks for the factory: %p", (id, factory) => {
  expect(engineId(id)).toEqual({ file: id.split("?")[0], factory })
})
