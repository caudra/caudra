import { expect, test } from "bun:test"

import { MODE_OPTION, MODEL_OPTION, PERMISSIONS_OPTION } from "@/acp/wire"
import type { SelectOption } from "@/controls/model"
import { raisedOption } from "#web/composer/pickers"

const MODES = [{ value: "build", name: "Build" }, { value: "plan", name: "Plan" }]
const PERMISSIONS = [{ value: "ask", name: "Ask" }, { value: "auto", name: "Auto" }, { value: "yolo", name: "YOLO" }]
const MODELS = [{ group: "openai", name: "OpenAI", options: [{ value: "gpt-a", name: "a" }, { value: "gpt-b", name: "b" }] }]

function option(id: string, currentValue: string, options: SelectOption["options"]): SelectOption {
  return { id, name: id, type: "select", currentValue, options } as SelectOption
}

test.each([
  ["the first mode", option(MODE_OPTION, "build", MODES), undefined],
  ["another mode", option(MODE_OPTION, "plan", MODES), MODE_OPTION],
  ["permissions that ask", option(PERMISSIONS_OPTION, "ask", PERMISSIONS), undefined],
  ["permissions that run every call", option(PERMISSIONS_OPTION, "yolo", PERMISSIONS), PERMISSIONS_OPTION],
  ["a model past the first", option(MODEL_OPTION, "gpt-b", MODELS), undefined],
])("%s is marked %p", (_, picked, raised) => {
  expect(raisedOption(picked)).toBe(raised)
})
