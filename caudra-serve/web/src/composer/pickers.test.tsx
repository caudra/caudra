import { expect, test } from "bun:test"
import { act } from "react"
import { createRoot } from "react-dom/client"

import { MODE_OPTION, MODEL_OPTION, PERMISSIONS_OPTION } from "@/acp/wire"
import type { SelectOption } from "@/controls/model"
import { createAppStore, StoreContext } from "@/store"
import { Pickers, pickerTip, providerGroups, raisedOption } from "#web/composer/pickers"

const MODES = [{ value: "build", name: "Build" }, { value: "plan", name: "Plan" }]
const EXTENDED_MODES = [...MODES, { value: "__proto__", name: "Review" }]
const PERMISSIONS = [{ value: "ask", name: "Ask" }, { value: "auto", name: "Auto" }, { value: "yolo", name: "YOLO" }]
const RUNS_EVERY_CALL = "Runs every call without asking."
const MODELS = [{ group: "openai", name: "OpenAI", options: [{ value: "gpt-a", name: "a" }, { value: "gpt-b", name: "b" }] }]

globalThis.IS_REACT_ACT_ENVIRONMENT = true

test("the picker keeps favorites first and groups search results by provider", () => {
  const model = { provider: "one", providerName: "First", id: "a", name: "A", contextWindow: 8192, fast: false, efforts: [] }
  const second = { ...model, id: "b", provider: "two", providerName: undefined }
  const other = { ...model, id: "c" }
  const favorite = { ...model, id: "d", favorite: true }
  const catalog = { defaultModel: model.id, models: [model, second, other, favorite] }
  const groups = (query: string) => providerGroups(catalog, query).map(({ name, models }) => [name, models.map(({ id }) => id)])
  expect(groups("")).toEqual([["Favorites", ["d"]], ["First", ["a", "c"]], ["two", ["b"]]])
  expect(groups("first")).toEqual([["Favorites", ["d"]], ["First", ["a", "c"]]])
  expect(groups("two")).toEqual([["two", ["b"]]])
  expect(groups("none")).toEqual([])
})

function option(id: string, currentValue: string, options: SelectOption["options"]): SelectOption {
  return { id, name: id, type: "select", currentValue, options } as SelectOption
}

test.each([
  ["flat", option(MODE_OPTION, "plan", EXTENDED_MODES), "clipboard-list"],
  ["grouped", option(MODE_OPTION, "__proto__", [{ group: "modes", name: "Modes", options: EXTENDED_MODES }]), "workflow"],
  ["permissions", option(PERMISSIONS_OPTION, "ask", PERMISSIONS), "shield-check"],
  ["grouped permissions", option(PERMISSIONS_OPTION, "yolo", [{ group: "access", name: "Access", options: PERMISSIONS }]), "shield-alert"],
])("%s choices have matching icons in the list and one on the trigger", async (_, mode, selected) => {
  const store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined
  })
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  try {
    await act(async () => root.render(<StoreContext value={store}><Pickers sessionId="session" options={[mode]} ready omitted={null} /></StoreContext>))
    const trigger = container.querySelector(`[data-testid="picker-${mode.id}"]`)!
    expect(trigger.querySelectorAll(`.lucide-${selected}`)).toHaveLength(1)
    await act(async () => void trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
    const items = [...document.querySelectorAll('[role="option"]')]
    const permissions = mode.id === PERMISSIONS_OPTION
    const icons = permissions ? ["shield-check", "shield-alert", "shield-alert"] : ["hammer", "clipboard-list", "workflow"]
    expect(items.map((item) => item.textContent)).toEqual((permissions ? PERMISSIONS : EXTENDED_MODES).map(({ name }) => name))
    for (const [index, icon] of icons.entries()) {
      expect(items[index].querySelector(`.lucide-${icon}[aria-hidden="true"]`)).not.toBeNull()
    }
  } finally {
    act(() => root.unmount())
    container.remove()
  }
})

test.each([
  ["the first mode", option(MODE_OPTION, "build", MODES), undefined],
  ["another mode", option(MODE_OPTION, "plan", MODES), MODE_OPTION],
  ["permissions that ask", option(PERMISSIONS_OPTION, "ask", PERMISSIONS), undefined],
  ["permissions that run every call", option(PERMISSIONS_OPTION, "yolo", PERMISSIONS), PERMISSIONS_OPTION],
  ["a model past the first", option(MODEL_OPTION, "gpt-b", MODELS), undefined],
])("%s is marked %p", (_, picked, raised) => {
  expect(raisedOption(picked)).toBe(raised)
})

test.each([
  ["a plain choice", option(MODE_OPTION, "plan", MODES), `${MODE_OPTION}: Plan`],
  ["a described choice", option(PERMISSIONS_OPTION, "yolo", [{ value: "yolo", name: "YOLO", description: RUNS_EVERY_CALL }]), `${PERMISSIONS_OPTION}: YOLO\n${RUNS_EVERY_CALL}`],
  ["a value no choice lists", option(MODE_OPTION, "review", MODES), MODE_OPTION],
])("the tip of %s names the option and its choice", (_, picked, tip) => {
  expect(pickerTip(picked)).toBe(tip)
})
