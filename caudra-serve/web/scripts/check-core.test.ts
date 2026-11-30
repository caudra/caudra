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
  checkCore(program, [program.getSourceFile(path)!], "fixture")
}

test.each([
  ["caches", 'caches.open("fixture")'],
  ["importScripts", 'importScripts("fixture.js")'],
  ["self", 'export const worker = self.registration'],
  ["caches", 'export const worker = { caches }'],
  ["caches", 'export const { caches: worker } = globalThis'],
  ["caches", 'export const { caches } = globalThis'],
  ["caches", 'export const worker = globalThis["caches"]'],
  ["addEventListener", 'globalThis.addEventListener?.("pagehide", () => {})'],
])("rejects the non-Hermes global %s in %s", (name, source) => {
  expect(() => check(source)).toThrow(`${name} is unavailable on Hermes`)
})

test("shared code can use phone globals and locals named like worker globals", () => {
  expect(() => check('export const read = (caches: string) => ({ caches, data: new TextEncoder().encode(caches), id: crypto.randomUUID() })')).not.toThrow()
})

test("shared code can wait for React Native's next frame as the browser's", () => {
  expect(() => check("export const later = (run: () => void) => cancelAnimationFrame(requestAnimationFrame(run))")).not.toThrow()
})
