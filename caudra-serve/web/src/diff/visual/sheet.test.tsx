import "#web/test/ironcalc"

import { afterEach, beforeEach, expect, jest, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { BinarySource } from "#web/binary/source"
import { SHOWN_WITHOUT } from "#web/media/sheet-words"
import { compareBooks, MAX_ALIGNED_CELLS, type BookSheet, type CompareMode } from "@/sheet/compare"
import { DIFF_MODE_LABELS, setDiffMode } from "./kind"
import { answered, BY_ADDRESS, CHANGE_LABELS, COMPARE_DEADLINE_MS, COMPARE_LABELS, COMPARED_TOO_LONG, LATER_COLUMNS, LATER_ROWS, LAYOUT_LABELS, linesChanged, renamedFrom, SHEET_ADDED, SHEET_REMOVED, SheetDiffView, sheetKind, type SheetSide } from "./sheet"
import { VisualDiff } from "./visual-diff"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const READ_ONLY = "A1 nests too deep, so the copy holds its value."
const DROPPED = "charts"
const SETTLE_TIMEOUT_MS = 5000
const mounted: Root[] = []
const real = { ...sheetKind }

/** A sheet whose rows hold `rows` from A1 on, each cell showing what was typed. */
function sheet(name: string, rows: readonly (readonly string[])[]): BookSheet {
  return {
    name,
    rows: new Map(rows.map((cells, row) => [row + 1, new Map(cells.map((input, column) => [column + 1, { input, shown: input, type: "text" as const, value: input, style: "" }]))])),
  }
}

/** A workbook side holding `sheets`, which the views here are handed already compared. */
type Book = { sheets: BookSheet[]; side: SheetSide }
const book = (sheets: BookSheet[], readOnly = "", dropped = ""): Book => ({ sheets, side: { bytes: new Uint8Array(), numbers: new Uint8Array(), readOnly, dropped } })

/** A sheet that fills one cell in each of its first `size` rows and columns, along the diagonal. */
function diagonal(size: number): BookSheet {
  return { name: "Q1", rows: new Map(Array.from({ length: size }, (_, index) => [index + 1, new Map([[index + 1, { input: "x", shown: "x", type: "text" as const, value: "x", style: "" }]])])) }
}

const OLD = book([sheet("Q1", [["id", "name"], ["1", "ada"], ["2", "grace"]]), sheet("Draft", [["a"], ["b"]]), sheet("Gone", [["x"]])])
const NEW = book([sheet("Q1", [["id", "name"], ["9", "new"], ["1", "ada"], ["2", "hopper"]]), sheet("Final", [["a"], ["b"], ["c"]])], READ_ONLY, DROPPED)
const SOURCE: BinarySource = { path: "budget.xlsx", side: () => ({ size: 1, kind: "application/zip" }), url: async () => "" }

beforeEach(() => {
  localStorage.clear()
  setDiffMode("sheet", "visual")
})

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  Object.assign(sheetKind, real)
})

async function render(node: React.ReactNode) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(node))
}

function view(mode: CompareMode = "both", chosen: CompareMode[] = [], books = { old: OLD, new: NEW }) {
  return <SheetDiffView source={SOURCE} sides={{ old: books.old.side, new: books.new.side }} changes={compareBooks(books.old.sheets, books.new.sheets, mode)} options={mode} setOptions={option => chosen.push(option)} />
}

const tabs = () => [...document.querySelectorAll('[role="tab"]')].map(tab => tab.textContent)
const cell = (label: string) => document.querySelector<HTMLElement>(`td[aria-label^="${label}"]`)
const click = (element: HTMLElement) => act(async () => element.click())
const button = (label: string) => [...document.querySelectorAll<HTMLElement>("button")].find(button => button.textContent === label)!
const radio = (group: string, label: string) => [...document.querySelectorAll<HTMLElement>(`[role="radiogroup"][aria-label="${group}"] [role="radio"]`)].find(option => option.textContent === label)!

test("each sheet's tab counts its changes and says what became of the sheet", async () => {
  await render(view())
  expect(tabs()).toEqual(["Q1 3", `Final (${renamedFrom("Draft")}) 1`, `Gone (${SHEET_REMOVED}) 1`])
})

test("the grid marks an inserted row as a band and each changed cell by how it changed", async () => {
  await render(view())
  const inserted = [...document.querySelectorAll("tbody th")].find(heading => heading.textContent === "+2")
  expect(inserted?.closest("tr")?.className).toContain("bg-emerald-500/10")
  expect([cell("A2")?.getAttribute("aria-label"), cell("B4")?.getAttribute("aria-label")]).toEqual([`A2 ${CHANGE_LABELS.added}: 9`, `B4 ${CHANGE_LABELS.changed}: hopper`])
  expect(cell("A3")).toBeNull()
})

test("the only value moved down a row counts the empty row inserted above it and shows where the value went", async () => {
  const moved = { old: book([{ name: "Q1", rows: new Map([[1, sheet("Q1", [["v"]]).rows.get(1)!]]) }]), new: book([{ name: "Q1", rows: new Map([[2, sheet("Q1", [["v"]]).rows.get(1)!]]) }]) }
  await render(view("both", [], moved))
  const headings = [...document.querySelectorAll("tbody th")].map(heading => heading.textContent)
  expect([tabs(), headings, document.body.textContent?.includes(linesChanged("row", { inserted: 1, deleted: 0 })!)]).toEqual([["Q1 1"], ["+1", "1→2"], true])
})

test("a changed cell in focus shows what it held before and after", async () => {
  await render(view())
  await act(async () => cell("B4")!.focus())
  const panel = document.querySelector('aside[aria-label="B4"]')
  expect(panel?.textContent).toContain("grace")
  expect(panel?.textContent).toContain("hopper")
})

test("Changes only lists the cells, and picking one shows it in the grid", async () => {
  await render(view())
  await click(radio("Sheet layout", LAYOUT_LABELS.list))
  const rows = [...document.querySelectorAll(`ol[aria-label="${LAYOUT_LABELS.list}"] button`)]
  expect(rows.map(row => row.textContent?.split(" ")[0])).toEqual(["Q1!A2", "Q1!B2", "Q1!B4"])

  await click(rows[2] as HTMLElement)
  expect(document.querySelector('aside[aria-label="B4"]')).not.toBeNull()
})

test("a removed cell and the changed cell that moved up to its address each open as themselves", async () => {
  const old = book([sheet("Q1", [["id", "name"], ["1", "ada"], ["2", "grace"], ["3", "alan"]])])
  const next = book([sheet("Q1", [["id", "name"], ["2", "grace hopper"], ["3", "alan"]])])
  await render(view("both", [], { old, new: next }))
  await click(radio("Sheet layout", LAYOUT_LABELS.list))
  const rows = () => [...document.querySelectorAll<HTMLElement>(`ol[aria-label="${LAYOUT_LABELS.list}"] button`)]
  expect(rows().map(row => row.textContent?.split(" ")[0])).toEqual(["Q1!A2", "Q1!B2", "Q1!B2"])

  const opened = async (index: number) => {
    await click(rows()[index])
    const panel = document.querySelector("aside")?.textContent ?? ""
    await click(radio("Sheet layout", LAYOUT_LABELS.list))
    return panel
  }
  const [removed, changed] = [await opened(1), await opened(2)]
  expect([removed.includes("ada"), removed.includes("hopper"), changed.includes("hopper")]).toEqual([true, false, true])
})

test("a change past the first rows and columns the grid draws is reached by paging both", async () => {
  /** A label atop each of 80 columns and a number down 300 rows, with `last` in the bottom right. */
  const wide = (last: string) => sheet("Q1", Array.from({ length: 300 }, (_, row) => row === 0
    ? Array.from({ length: 80 }, (_, column) => `h${column}`)
    : [String(row), ...Array.from({ length: 78 }, () => ""), ...row === 299 ? [last] : []]))
  await render(view("both", [], { old: book([wide("")]), new: book([wide("late")]) }))
  expect(cell("CB300")).toBeNull()

  await click(button(LATER_ROWS))
  await click(button(LATER_COLUMNS))
  expect(cell("CB300")?.getAttribute("aria-label")).toBe(`CB300 ${CHANGE_LABELS.added}: late`)
})

test("the toggle narrows the changes to formulas or values", async () => {
  const chosen: CompareMode[] = []
  await render(view("both", chosen))
  await click(radio("Cell changes", COMPARE_LABELS.formulas))
  expect(chosen).toEqual(["formulas"])
})

test("a removed sheet shows its old cells", async () => {
  await render(view())
  await click([...document.querySelectorAll<HTMLElement>('[role="tab"]')][2])
  expect(cell("A1")?.getAttribute("aria-label")).toBe(`A1 ${CHANGE_LABELS.removed}: x`)
})

test("an added sheet says so", async () => {
  await render(view("both", [], { old: book([]), new: NEW }))
  expect(tabs()[0]).toBe(`Q1 (${SHEET_ADDED}) 8`)
})

test("a sheet compared by address says so, and the sides' notices show once", async () => {
  const far = diagonal(Math.sqrt(MAX_ALIGNED_CELLS) + 1)
  await render(view("both", [], { old: book([far]), new: book([far], READ_ONLY, DROPPED) }))
  expect(document.body.textContent).toContain(BY_ADDRESS)
  expect(document.body.textContent).toContain(READ_ONLY)
  expect(document.body.textContent).toContain(`${SHOWN_WITHOUT} ${DROPPED}`)
})

test("a workbook's diff opens Visual first, with Source and Hex beside it", async () => {
  sheetKind.load = async (_source, side) => side === "old" ? OLD.side : NEW.side
  sheetKind.compare = async () => compareBooks(OLD.sheets, NEW.sheets, "both")
  await render(<VisualDiff kind="sheet" source={SOURCE} text="the text" hex={() => "the hex"} />)
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!document.querySelector('[data-testid="sheet-diff"]')) {
    if (Date.now() > deadline) throw new Error("timed out")
    await act(async () => { await Bun.sleep(1) })
  }
  expect([...document.querySelectorAll('[aria-label="Diff view"] [role="radio"]')].map(option => option.textContent)).toEqual([DIFF_MODE_LABELS.visual, DIFF_MODE_LABELS.source, DIFF_MODE_LABELS.hex])
})

test("a comparison that runs past the deadline is refused and its worker ended", async () => {
  const ended: boolean[] = []
  const silent = { postMessage() {}, terminate: () => ended.push(true) } as unknown as Worker
  jest.useFakeTimers()
  try {
    const answer = answered(silent, { module: {} as WebAssembly.Module, old: null, next: null, language: "en" }, new AbortController().signal)
    jest.advanceTimersByTime(COMPARE_DEADLINE_MS)
    expect(await answer.catch((error: Error) => error.message)).toBe(COMPARED_TOO_LONG)
  } finally {
    jest.useRealTimers()
  }
  expect(ended).toEqual([true])
})
