import { expect, test } from "bun:test"

import { setupChecklist } from "@/setup/checklist"

const ready = { ready: true, model: "llama", provider: "ollama", reason: null }

test("each step reflects what exists, regardless of the order it was done in", () => {
  expect(setupChecklist(false, ready, false, false)?.map(step => step.done)).toEqual([false, true, false])
  expect(setupChecklist(true, null, true, false)?.map(step => step.done)).toEqual([true, false, true])
})

test("a finished or hidden checklist has no rows", () => {
  expect(setupChecklist(true, ready, true, false)).toBeNull()
  expect(setupChecklist(false, null, false, true)).toBeNull()
})
