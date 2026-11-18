import { expect, mock, test } from "bun:test"

import { reducesEffects, type Effects } from "#web/components/effects"
import type { Gpu } from "#web/lib/gpu"

test.each<[Effects, Gpu, boolean, boolean]>([
  ["auto", "hardware", false, false],
  ["auto", "software", false, true],
  ["auto", "none", false, true],
  ["auto", "hardware", true, true],
  ["full", "software", true, false],
  ["reduced", "hardware", false, true],
])("%p on a %p GPU, less transparency %p, reduces effects: %p", (chosen, gpu, lessTransparency, reduced) => {
  expect(reducesEffects(chosen, () => gpu, lessTransparency)).toBe(reduced)
})

test.each<Effects>(["full", "reduced"])("%p never checks the GPU", (chosen) => {
  const gpu = mock((): Gpu => "software")

  reducesEffects(chosen, gpu, false)

  expect(gpu).not.toHaveBeenCalled()
})
