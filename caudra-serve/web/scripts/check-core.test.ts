import { expect, test } from "bun:test"
import ts from "typescript"

import { checkCore } from "./check-core"
import { core } from "./core-program"

function check(source: string) {
  const path = `${core}/fixture.ts`
  const options: ts.CompilerOptions = { strict: true, skipLibCheck: true, types: [], lib: ["lib.es2023.d.ts", "lib.webworker.d.ts"] }
  const host = ts.createCompilerHost(options)
  const read = host.readFile
  host.readFile = (name) => name === path ? source : read(name)
  const program = ts.createProgram([path], options, host)
  checkCore(program)
}

test("the client core rejects DOM globals", () => {
  expect(() => check("export const title = document.title")).toThrow("Cannot find name 'document'")
})

test("the client core rejects lazy imports of browser packages", () => {
  expect(() => check('export const load = () => import("react-dom/client")')).toThrow("browser-only import react-dom/client")
})

test("the client core can use Web Crypto without the DOM", () => {
  expect(() => check("export const subtle = crypto.subtle")).not.toThrow()
})
