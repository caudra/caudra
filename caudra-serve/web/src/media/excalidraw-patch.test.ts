import { sanitizeUrl } from "@braintree/sanitize-url"
import { expect, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"

import { restoredLink } from "@/drawing/scene"

const DIST = new URL("../../node_modules/@excalidraw/excalidraw/dist/", import.meta.url)
const COUNTER = "globalThis.__excalidrawPaintErrors"
const SANITIZE_URL = "@braintree/sanitize-url"
/** The handler each build's renderer calls with an element it failed to paint, and its body. */
const HANDLERS: Record<string, RegExp> = {
  dev: /var logElementRenderError = \(error, element\) => \{([^}]*)console\.error\(/g,
  prod: /=\((\w),(\w)\)=>\{([^}]*)console\.error\(\1,\2\.id,\2\.x,\2\.y,\2\.width,\2\.height\)\}/g,
}

test.each(Object.entries(HANDLERS))("the %s build of the pinned Excalidraw counts each element its renderer fails to paint", (build, handler) => {
  const folder = new URL(`${build}/`, DIST)
  const code = readdirSync(folder)
    .filter((name) => name.endsWith(".js"))
    .map((name) => readFileSync(new URL(name, folder), "utf8"))
    .join("\n")
  const bodies = [...code.matchAll(handler)].map((match) => match.at(-1))
  expect(bodies.length).toBeGreaterThan(0)
  for (const body of bodies) expect(body).toContain(COUNTER)
})

test("the sanitize-url the gate is checked against is the one the pinned Excalidraw depends on", () => {
  const manifest = (url: URL) => JSON.parse(readFileSync(url, "utf8"))
  const pinned = manifest(new URL("../package.json", DIST)).dependencies[SANITIZE_URL]
  expect(manifest(new URL(`../../node_modules/${SANITIZE_URL}/package.json`, import.meta.url)).version).toBe(pinned)
})

test.each([
  ["decimal references", "https://example.com/a&#769;&#769;&#769"],
  ["references String.fromCharCode reads", "https://example.com/a&#0x301;&#66305;&#769e0;&#00769&#0o1401;&#0b1100000001;"],
  ["references String.fromCharCode reads as nothing", "https://example.com/a&#x301;&#1_0;&#Infinity;&#1e20;&#zz;"],
  ["a surrogate pair written as two references", "https://example.com/&#55357;&#56832;"],
  ["what restore drops between marks", "https://example.com/a\u0301\u0001\u0301\u009f\u0301\u2000\u0301\u200d\u0301\ufeff\u0301&Tab;\u0301&NEWLINE;\u0301"],
])("the gate reads an embed's link with %s as the pinned sanitize-url restores it", (_, link) => {
  expect(restoredLink(link)).toBe(sanitizeUrl(link))
})
