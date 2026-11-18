import { afterEach, beforeEach, expect, spyOn, test, type Mock } from "bun:test"
import { Glob } from "bun"
import { readFileSync } from "node:fs"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ListPicker } from "#web/components/list-picker"
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Textarea } from "#web/components/ui/textarea"
import { COARSE_POINTER } from "#web/lib/soft-keyboard"

const SOURCES = new URL("../..", import.meta.url).pathname
const FIELD_LABEL = "Name"
const PICKED = "Second"
/** A raw field that takes the focus as it mounts, outside the shared components that keep the keyboard down. */
const RAW_AUTO_FOCUS = /<(input|textarea)\b[^<]*?\bautoFocus\b/
/** Raw fields allowed to raise the keyboard as they mount, and why. */
const RAISES_KEYBOARD: Record<string, string> = {
  "annotate/editor.tsx": "a tap on the image places the text field there",
}

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true

let media: Mock<typeof matchMedia>
let coarse = true
const mounted: Root[] = []

beforeEach(() => {
  coarse = true
  media = spyOn(window, "matchMedia").mockImplementation(
    (query) => ({ matches: query === COARSE_POINTER && coarse, media: query, addEventListener: () => undefined, removeEventListener: () => undefined }) as unknown as MediaQueryList
  )
})

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  media.mockRestore()
  document.body.replaceChildren()
})

function mount(node: ReactNode) {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(node))
}

const field = () => document.querySelector<HTMLElement>(`[aria-label="${FIELD_LABEL}"]`)!

test.each([
  ["an_input_with_a_finger", () => <Input autoFocus aria-label={FIELD_LABEL} />, true, false],
  ["an_input_with_a_mouse", () => <Input autoFocus aria-label={FIELD_LABEL} />, false, true],
  ["a_textarea_with_a_finger", () => <Textarea autoFocus aria-label={FIELD_LABEL} />, true, false],
  ["a_textarea_with_a_mouse", () => <Textarea autoFocus aria-label={FIELD_LABEL} />, false, true],
])("auto_focus_on_%s", (_name, render, isCoarse, focused) => {
  coarse = isCoarse
  mount(render())
  expect(document.activeElement === field()).toBe(focused)
})

test.each([
  ["with_a_finger_focuses_the_dialog_itself", true, false],
  ["with_a_mouse_focuses_its_first_field", false, true],
])("a_dialog_opening_on_a_field_%s", (_name, isCoarse, focused) => {
  coarse = isCoarse
  mount(
    <Dialog open>
      <DialogContent>
        <DialogTitle>Rename</DialogTitle>
        <DialogDescription>Give it a name.</DialogDescription>
        <Input aria-label={FIELD_LABEL} />
      </DialogContent>
    </Dialog>
  )
  expect(document.activeElement === field()).toBe(focused)
  expect(document.activeElement?.getAttribute("role")).toBe(focused ? null : "dialog")
})

test("no raw field raises the keyboard as it mounts, except where a tap asked for it", () => {
  const raising = [...new Glob("**/*.tsx").scanSync(SOURCES)]
    .filter((file) => !file.endsWith(".test.tsx") && !file.startsWith("components/ui/"))
    .filter((file) => RAW_AUTO_FOCUS.test(readFileSync(`${SOURCES}${file}`, "utf8")))
  expect(raising.sort()).toEqual(Object.keys(RAISES_KEYBOARD).sort())
})

test("a picker opened with a finger still takes the arrow keys and Enter from a keyboard", () => {
  const picked: string[] = []
  const pick = (label: string) => ({ key: label, label, pick: () => picked.push(label) })
  mount(<ListPicker title="New" description="Open a tab." label={FIELD_LABEL} items={[pick("First"), pick(PICKED)]} close={() => undefined} />)
  const dialog = document.activeElement!
  expect(dialog.getAttribute("role")).toBe("dialog")
  for (const key of ["ArrowDown", "Enter"]) act(() => { dialog.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true })) })
  expect(picked).toEqual([PICKED])
})
