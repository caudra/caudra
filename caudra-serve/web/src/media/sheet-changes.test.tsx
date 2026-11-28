import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { formatTime } from "@/devices/text"
import type { SheetCell, SheetOutput } from "@/media/schema"
import type { CellRect } from "@/media/sheet"
import type { TurnWrites } from "@/sheet/changes"
import type { Revert } from "@/sheet/revert"
import { SheetChanges, type RevertState } from "./sheet-changes"
import { CHANGES, NO_NET_CHANGE, REVERT_BLOCKS, REVERT_CHANGES, formatLine, moreCells } from "./sheet-words"

const TITLE = "Raise the rent"
const PATH = "/project/budget.xlsx"
const [STARTED, HALFWAY, LEFT] = ["0", "1", "2"].map((digit) => digit.repeat(64))
const ENDED = 1_764_000_000_000
const UNLISTED = 3
const RAISED_RENT = cell("B2", "content", "1300", 1300, { input: "1200", shown: "1,200" })
const FOOD = cell("A3", "content", "Food", "Food")
const TOTAL = cell("B4", "value", "=SUM(B2:B3)", 1600, { input: "=SUM(B2:B3)", shown: "1,500" })
const BOLD_HEADING = cell("A1", "format", "Item", "Item", { input: "Item", shown: "Item" })
const BOLD_COST = cell("B1", "format", "Cost", "Cost", { input: "Cost", shown: "Cost" })
const REVERT: Revert = { preimage: { sha256: STARTED, bytes: 1 }, expected: LEFT }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function cell(address: string, kind: SheetCell["kind"], input: string, value: SheetCell["value"], before?: SheetCell["before"]): SheetCell {
  return { sheet: "Q1", cell: address, kind, input, value, ...(before ? { before } : {}) }
}

function output(from: string, to: string, changed: SheetCell[], more?: number): SheetOutput {
  return { action: "set", path: PATH, media: { sha256: to, bytes: 1 }, before_media: { sha256: from, bytes: 1 }, sheets: ["Q1"], changed, text: "", ...(more ? { more } : {}) }
}

/** The turn that raised the rent, then added a row for food, which recomputed the total. */
const RAISED: TurnWrites = {
  session: "s",
  turn: "t",
  at: ENDED,
  outputs: [output(STARTED, HALFWAY, [RAISED_RENT, BOLD_HEADING, BOLD_COST]), output(HALFWAY, LEFT, [FOOD, TOTAL])],
}

/** Shows `writes`, answering what its rows selected and the reverts it handed over. */
function show(writes: TurnWrites = RAISED, revert: RevertState | null = null) {
  const selected: [string, CellRect][] = []
  const reverted: Revert[] = []
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() =>
    root.render(<SheetChanges writes={writes} title={TITLE} revert={revert} onRevert={(chosen) => reverted.push(chosen)} select={(sheet, rect) => selected.push([sheet, rect])} />)
  )
  return { selected, reverted }
}

const heading = () => document.querySelector<HTMLButtonElement>("h3 button")!
const rows = () => [...document.querySelectorAll("li")]
/** Each row's lines: the address, what was typed, and any values, or the row's one line. */
const lines = () =>
  rows().map((row) => {
    const parts = [...row.querySelectorAll("span")].map((part) => part.textContent)
    return parts.length ? parts : [row.textContent]
  })

function button(text: string): HTMLButtonElement {
  const found = [...document.querySelectorAll("button")].find((candidate) => candidate.textContent === text)
  if (!found) throw new Error(`no ${text} button`)
  return found
}

test("each changed cell shows what was typed before and after, a formula's values where they differ, and formatting alone one line per sheet", () => {
  show()

  expect(heading().textContent).toBe(`${CHANGES} (5)`)
  expect(document.body.textContent).toContain(`${TITLE} · ${formatTime(ENDED)}`)
  expect(lines()).toEqual([
    ["Q1!B2", "1200 → 1300"],
    ["Q1!A3", "empty → Food"],
    ["Q1!B4", "=SUM(B2:B3)", "Value 1,500 → 1600"],
    [formatLine(2, "Q1!A1:B1")],
  ])
})

test("the cells a turn changed past those its calls listed are counted", () => {
  show({ ...RAISED, at: null, outputs: [output(STARTED, LEFT, [RAISED_RENT], UNLISTED)] })

  expect(heading().textContent).toBe(`${CHANGES} (${1 + UNLISTED})`)
  expect(lines().at(-1)).toEqual([moreCells(UNLISTED)])
  expect(document.body.textContent).not.toContain("·")
})

test("a turn that put every cell back as it found it says so", () => {
  const undone = cell("B2", "content", "1200", 1200, { input: "1300", shown: "1,300" })
  show({ ...RAISED, outputs: [output(STARTED, HALFWAY, [RAISED_RENT]), output(HALFWAY, LEFT, [undone])] })

  expect(heading().textContent).toBe(`${CHANGES} (0)`)
  expect(lines()).toEqual([[NO_NET_CHANGE]])
})

test("a row selects its cell, and a formatting line the block around its cells", () => {
  const { selected } = show()
  act(() => rows()[0].querySelector("button")!.click())
  act(() => rows()[3].querySelector("button")!.click())

  expect(selected).toEqual([
    ["Q1", { top: 2, left: 2, bottom: 2, right: 2 }],
    ["Q1", { top: 1, left: 1, bottom: 1, right: 2 }],
  ])
})

test("the heading folds the list away and back", () => {
  show(RAISED, { revert: REVERT })
  act(() => heading().click())

  expect(heading().getAttribute("aria-expanded")).toBe("false")
  expect(rows()).toEqual([])
  expect(document.body.textContent).not.toContain(REVERT_CHANGES)
  act(() => heading().click())
  expect(rows()).toHaveLength(4)
})

test("Revert these changes hands the revert over", () => {
  const { reverted } = show(RAISED, { revert: REVERT })
  act(() => button(REVERT_CHANGES).click())

  expect(reverted).toEqual([REVERT])
})

test.each(Object.entries(REVERT_BLOCKS) as [keyof typeof REVERT_BLOCKS, string][])("a revert blocked as %p stays disabled and says why", (blocked, reason) => {
  const { reverted } = show(RAISED, { blocked })
  const revert = button(REVERT_CHANGES)
  act(() => revert.click())

  expect(revert.disabled).toBe(true)
  expect(document.getElementById(revert.getAttribute("aria-describedby")!)?.textContent).toBe(reason)
  expect(reverted).toEqual([])
})

test("a view that cannot revert offers no revert", () => {
  show(RAISED, null)

  expect(document.body.textContent).not.toContain(REVERT_CHANGES)
})
