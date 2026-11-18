import { expect, test } from "bun:test"

import type { Gpu } from "#web/lib/gpu"
import { rendererChoice, rendererFor, type Renderer } from "#web/terminal/renderer"

test.each<[Gpu, Renderer]>([
  ["hardware", "webgl"],
  ["software", "dom"],
  ["none", "dom"],
])("a %p GPU draws terminals with %p", (gpu, renderer) => {
  expect(rendererFor(gpu)).toBe(renderer)
})

test("the page chooses once, and every terminal after WebGL failed uses the DOM renderer", () => {
  const probed: Renderer[] = []
  const choice = rendererChoice(() => {
    probed.push("webgl")
    return "webgl"
  })

  const first = choice.current()
  const second = choice.current()
  choice.failed()

  expect([first, second, choice.current()]).toEqual(["webgl", "webgl", "dom"])
  expect(probed).toHaveLength(1)
})
