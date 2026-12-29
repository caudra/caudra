import { act, useState } from "react"
import { afterEach, expect, test } from "bun:test"

import { EntryField } from "#web/spaces/entry-field"
import { click, mount, press, testId, testIds, type, unmount } from "#web/test/spaces"
import { LIST_FAILED, TYPE_INSTEAD } from "@/spaces/text"
import { spacesHub } from "@/test/spaces"

const ENTRIES = [{ id: "one" }, { id: "two", off: true }, { id: "three", name: "Third" }]
const GROUPS = [
  { title: "Fruit", entries: [{ id: "apple" }, { id: "apricot" }, { id: "melon", off: true }] },
  { title: "Tools", entries: [{ id: "apple-corer" }], members: [{ id: "apple-corer" }, { id: "knife" }] },
  { title: "Gone", entries: [{ id: "typewriter", group: "Machines", off: true }] },
]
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

function Search({ start = [] }: { start?: string[] }) {
  const [value, setValue] = useState("")
  const [names, setNames] = useState(start)
  const turn = (ids: string[], on: boolean) => setNames(on ? [...names, ...ids.filter((id) => !names.includes(id))] : names.filter((id) => !ids.includes(id)))
  return <EntryField testId="choice" label="Search" value={value} onChange={setValue} lists={GROUPS} ticked={names}
    pick={({ id }) => turn([id], !names.includes(id))} pickAll={turn} said={{ text: "Tick a name", finds: value !== "" }} />
}
/** Each group with what its box says, and the entries it shows. */
const shownGroups = () => testIds("choice-group").map((heading) => [heading.textContent, heading.getAttribute("aria-selected"), testIds("choice-option", heading.closest<HTMLElement>("[role=group]")!).map(({ dataset }) => dataset.id)])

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

test("the box of a group takes all that the search finds in it, also what is listed further up, but nothing that is off", async () => {
  await mount(spacesHub(), <Search />)
  expect(shownGroups().slice(0, 2)).toEqual([["Fruit", "false", ["apple", "apricot", "melon"]], ["Tools", "false", ["apple-corer"]]])
  await click(testIds("choice-group")[1]!)
  await click(testIds("choice-option")[0]!)
  expect(shownGroups().slice(0, 2)).toEqual([["Fruit1 of 2", "false", ["apple", "apricot", "melon"]], ["Tools2 of 2", "true", ["apple-corer"]]])
  await click(testIds("choice-group")[0]!)
  expect(picked()).toEqual(["apple", "apricot", "apple-corer"])
  await type(input(), "ap")
  await click(testIds("choice-group")[0]!)
  await type(input(), "")
  expect([picked(), shownGroups()[0]![0]]).toEqual([["apple-corer"], "Fruit"])
})

test("a row that cannot be given up counts in its group and keeps its tick, and a group of such rows has nothing to press", async () => {
  await mount(spacesHub(), <Search start={["melon", "typewriter"]} />)
  const headings = () => shownGroups().map(([says, on]) => [says, on])
  expect(headings()).toEqual([["Fruit1 of 3", "false"], ["Tools", "false"], ["Gone1 of 1", "true"]])
  await click(testIds("choice-group")[0]!)
  expect(headings()[0]).toEqual(["Fruit3 of 3", "true"])
  await click(testIds("choice-group")[0]!)
  await click(testIds("choice-group")[2]!)
  expect([picked(), testIds("choice-group").map((heading) => heading.getAttribute("aria-disabled"))]).toEqual([["melon", "typewriter"], [null, null, "true"]])
})

test("the arrow keys go on from a pressed row, wherever the keyboard was", async () => {
  await mount(spacesHub(), <><input type="radio" data-testid="way" /><Search /></>)
  const at = () => [document.activeElement === input(), input().getAttribute("aria-activedescendant")]
  for (const row of [testIds("choice-group")[0]!, testIds("choice-option")[0]!]) {
    act(() => testId("way")!.focus())
    await click(row)
    expect(at()).toEqual([true, row.id])
  }
  await press(input(), "ArrowDown")
  expect(at()).toEqual([true, testIds("choice-option")[1]!.id])
})

test("every word of a search counts, the title of a group too, and Enter goes to the first match before it ticks", async () => {
  await mount(spacesHub(), <Search />)
  testId("choice-list")!.scrollTop = 40
  await type(input(), "machines")
  expect(shownGroups()).toEqual([["Gone", "false", ["typewriter"]]])
  await type(input(), "TOOLS app")
  expect([testId("choice-list")!.scrollTop, shownGroups()]).toEqual([0, [["Tools", "false", ["apple-corer"]]]])
  await press(input(), "Enter")
  expect([picked(), input().getAttribute("aria-activedescendant")]).toEqual([[], testId("choice-option")!.id])
  await press(input(), "Enter")
  expect([picked(), input().value]).toEqual([["apple-corer"], "TOOLS app"])
  await press(input(), "ArrowUp")
  expect(input().getAttribute("aria-activedescendant")).toBe(testId("choice-group")!.id)
  await press(input(), "Enter")
  expect(picked()).toEqual([])
})
