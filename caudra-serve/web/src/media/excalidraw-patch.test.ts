import { expect, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"

const DIST = new URL("../../node_modules/@excalidraw/excalidraw/dist/", import.meta.url)
const COUNTER = "globalThis.__excalidrawPaintErrors"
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
