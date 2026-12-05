import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { lineAt, lineOfPosition, lineStarts, positionOfLine, RESIZE_SPLIT, SplitPane } from "./text-view"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const TEXT = "# Title\n\nFirst line\r\nSecond\n"
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  localStorage.clear()
})

test("each line starts after the line break before it", () => {
  expect(lineStarts(TEXT)).toEqual([0, 8, 9, 21, 28])
})

test.each([
  [0, 1],
  [7, 1],
  [8, 2],
  [15, 3],
  [21, 4],
  [500, 5],
])("offset %p lies on line %p", (offset, line) => {
  expect(lineAt(lineStarts(TEXT), offset)).toBe(line)
})

test("the editor's top line is its offset and its share of the lines, and back", () => {
  const starts = lineStarts(TEXT)

  expect(positionOfLine(starts, 3)).toEqual({ fraction: 0.5, offset: 9 })
  expect(positionOfLine(starts, 99)).toEqual({ fraction: 1, offset: 28 })
  expect(lineOfPosition(starts, { fraction: 0.9, offset: 10 })).toBe(3)
  expect(lineOfPosition(starts, { fraction: 0.5 })).toBe(3)
})

test("the divider moves with the arrow keys within its bounds, and the split is remembered", async () => {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(<SplitPane family="markdown" editor="editor" preview="preview" />))
  const divider = () => container.querySelector<HTMLElement>(`[role="separator"][aria-label="${RESIZE_SPLIT}"]`)!
  const press = (key: string) => act(async () => { divider().dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true })) })
  expect(divider().getAttribute("aria-valuenow")).toBe("50")

  await press("ArrowRight")
  expect(divider().getAttribute("aria-valuenow")).toBe("55")

  await press("Home")
  await press("ArrowLeft")
  expect(divider().getAttribute("aria-valuenow")).toBe("20")

  act(() => root.unmount())
  mounted.splice(0)
  const again = createRoot(container)
  mounted.push(again)
  await act(async () => again.render(<SplitPane family="markdown" editor="editor" preview="preview" />))
  expect(divider().getAttribute("aria-valuenow")).toBe("20")
})
