import { act, useState } from "react"
import { afterEach, expect, test } from "bun:test"

import { EntryField } from "#web/spaces/entry-field"
import { click, mount, press, testId, testIds, type, unmount } from "#web/test/spaces"
import { LIST_FAILED, TYPE_INSTEAD } from "@/spaces/text"
import { spacesHub } from "@/test/spaces"

const ENTRIES = [{ id: "one" }, { id: "two", off: true }, { id: "three", name: "Third" }]
const input = () => testId("choice") as HTMLInputElement
const picked = () => testIds("choice-option").filter((row) => row.getAttribute("aria-selected") === "true").map((row) => row.dataset.id)

function Choices({ over, failed }: { over?: boolean; failed?: boolean }) {
  const [value, setValue] = useState("")
  const [names, setNames] = useState<string[]>([])
  const take = (id: string) => {
    setNames(names.includes(id) ? names.filter((other) => other !== id) : [...names, id])
    setValue("")
  }
  return <>
    <EntryField testId="choice" label="Choose" value={value} onChange={setValue} ticked={names} over={over}
      lists={failed ? [] : [{ title: "Names", entries: ENTRIES }]} status={failed ? "failed" : undefined}
      pick={({ id }) => take(id)} own={over ? undefined : value && value !== "?" ? () => take(value) : null}
      said={value === "?" ? { text: "Unknown", wrong: true, fixes: [{ label: "Use one", take: "one" }] } : { text: "Pick a name" }} />
    <output>{names.join(",")}</output>
  </>
}

afterEach(unmount)

test("arrow keys skip disabled rows, Enter toggles several options and focus stays in the field", async () => {
  await mount(spacesHub(), <Choices />)
  act(() => input().focus())
  for (const key of ["ArrowDown", "Enter", "ArrowDown", "Enter"]) await press(input(), key)
  expect(picked()).toEqual(["one", "three"])
  expect(input().getAttribute("aria-activedescendant")).toBe(testIds("choice-option")[2]!.id)
  await press(input(), "Enter")
  expect([picked(), document.activeElement === input()]).toEqual([["one"], true])
})

test("moving the pointer across a row leaves Enter to add the typed text", async () => {
  await mount(spacesHub(), <Choices />)
  await type(input(), "th")
  const row = testId("choice-option")!
  for (const event of ["pointermove", "pointerout"]) await act(async () => void row.dispatchEvent(new PointerEvent(event, { bubbles: true })))
  await press(input(), "Enter")
  expect(document.querySelector("output")?.textContent).toBe("th")
})

test("the Enter that finishes a composition in Safari does not add the text", async () => {
  await mount(spacesHub(), <Choices />)
  await type(input(), "東京")
  await act(async () => void input().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", keyCode: 229, bubbles: true })))
  expect([input().value, document.querySelector("output")?.textContent]).toEqual(["東京", ""])
})

test("a single search result stays unpicked until the user chooses it, and Escape leaves the popup", async () => {
  await mount(spacesHub(), <Choices over />)
  await type(input(), "Third")
  expect(testIds("choice-option")).toHaveLength(1)
  await press(input(), "Enter")
  expect(document.querySelector("output")?.textContent).toBe("")
  await press(input(), "ArrowUp")
  expect(input().getAttribute("aria-expanded")).toBe("true")
  await press(input(), "Escape")
  expect([input().getAttribute("aria-expanded"), input().value]).toEqual(["false", "Third"])
})

test("a correction fills the field and the user can add a name even if the list failed", async () => {
  await mount(spacesHub(), <Choices failed />)
  expect(testId("choice-list")?.textContent).toBe(`${LIST_FAILED} ${TYPE_INSTEAD}`)
  await type(input(), "?")
  await click(testId("choice-fix"))
  expect([input().value, document.activeElement === input(), document.querySelector("output")?.textContent]).toEqual(["one", true, ""])
  await press(input(), "Enter")
  await type(input(), "own")
  await click(testId("choice-add"))
  expect(document.querySelector("output")?.textContent).toBe("one,own")
})
