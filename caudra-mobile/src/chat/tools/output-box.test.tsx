import { afterEach, beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { setStringAsync } from "expo-clipboard"
import { Dimensions, StyleSheet, type TextStyle, type ViewStyle } from "react-native"

import { COARSE_BOX_LINES, NO_OUTPUT, NO_OUTPUT_YET, PAUSED, RESUME } from "@/chat/output-box"
import { BOX_PADDING, linesHeight, OutputBox, type BoxStatus } from "~/chat/tools/output-box"

const RUNNING: BoxStatus = { running: true, label: "Running" }
const ENDED_LABEL = "Exit 0 · 1.2s"
const ENDED: BoxStatus = { running: false, label: ENDED_LABEL }
const FILTERED = "1 passed"
const RAW = "test a ... ok\ntest b ... ok\n1 passed\n"
const MANY_LINES = 12
const PRINTED_IN_ALL = 100
const LINES_ABOVE = "↑ 4 lines above"
const EARLIER_LINES = "↑ 92 earlier lines"
const DEFAULT_SCALE = 1
const LARGE_SCALE = 2
const SCROLLED_BACK = { contentOffset: { x: 0, y: 0 }, contentSize: { width: 100, height: 500 }, layoutMeasurement: { width: 100, height: 100 } }
const AT_THE_END = { ...SCROLLED_BACK, contentOffset: { x: 0, y: 400 } }

function setFontScale(fontScale: number) {
  Dimensions.set({ window: { ...Dimensions.get("window"), fontScale }, screen: { ...Dimensions.get("screen"), fontScale } })
}

beforeEach(() => {
  jest.clearAllMocks()
  setFontScale(DEFAULT_SCALE)
})
afterEach(() => {
  setFontScale(DEFAULT_SCALE)
})

/** `count` numbered lines, from line `from`. */
function lines(count: number, from = 1): string {
  return Array.from({ length: count }, (_, index) => `line ${from + index}`).join("\n")
}

function box(text: string, status: BoxStatus, extra: { printedLines?: number; raw?: string | null } = {}) {
  return <OutputBox text={text} status={status} cap={COARSE_BOX_LINES} {...extra} />
}

const scroller = () => screen.getByTestId("output-box-scroll")
const status = () => screen.getByTestId("output-box-status")
const pill = () => screen.queryByTestId("output-box-pill")
const heightOf = (node: ReturnType<typeof screen.getByTestId>) => (StyleSheet.flatten(node.props.style) as ViewStyle).height
const lineStyle = () => StyleSheet.flatten(screen.getByTestId("output-box-text").props.style) as TextStyle

async function scrollBack() {
  await fireEvent.scroll(scroller(), { nativeEvent: SCROLLED_BACK })
}

test("a running box grows a whole line at a time up to its cap and never gets shorter while it shows", async () => {
  const { rerender } = await render(box(lines(3), RUNNING))
  expect(heightOf(scroller())).toBe(linesHeight(3, DEFAULT_SCALE))
  await rerender(box(lines(MANY_LINES), RUNNING))
  expect(heightOf(scroller())).toBe(linesHeight(COARSE_BOX_LINES, DEFAULT_SCALE))
  await rerender(box(lines(2), RUNNING))
  expect(heightOf(scroller())).toBe(linesHeight(COARSE_BOX_LINES, DEFAULT_SCALE))
})

test("at twice the font size each line is twice as tall, the box still holds whole lines up to its cap, and the count above stays", async () => {
  const { rerender } = await render(box(lines(MANY_LINES), RUNNING))
  const { fontSize, lineHeight } = lineStyle()
  const statusHeight = heightOf(status()) as number
  await act(async () => setFontScale(LARGE_SCALE))
  await rerender(box(lines(MANY_LINES), RUNNING))
  const scaled = lineStyle()
  expect(scaled).toMatchObject({ fontSize: fontSize! * LARGE_SCALE, lineHeight: lineHeight! * LARGE_SCALE, includeFontPadding: false })
  expect(screen.getByTestId("output-box-text").props.allowFontScaling).toBe(false)
  expect(heightOf(scroller())).toBe(COARSE_BOX_LINES * scaled.lineHeight! + 2 * BOX_PADDING)
  expect(heightOf(status())).toBeGreaterThanOrEqual(Math.max(statusHeight, scaled.lineHeight!))
  expect(status()).toHaveTextContent(new RegExp(LINES_ABOVE))
})

test("an ended box keeps the height it grew to and shows the result in place of what was printed", async () => {
  const { rerender } = await render(box(lines(MANY_LINES), RUNNING))
  await rerender(box(FILTERED, ENDED))
  expect(heightOf(scroller())).toBe(linesHeight(COARSE_BOX_LINES, DEFAULT_SCALE))
  expect(scroller()).toHaveTextContent(FILTERED)
  expect(screen.getAllByTestId("output-box")).toHaveLength(1)
})

test("a box that mounts ended is as tall as its result up to its cap", async () => {
  await render(box(lines(2), ENDED))
  expect(heightOf(scroller())).toBe(linesHeight(2, DEFAULT_SCALE))
})

test.each<[string, string, BoxStatus, string]>([
  ["nothing printed yet says so inside the box", "", RUNNING, NO_OUTPUT_YET],
  ["nothing printed once ended says so inside the box", "", ENDED, NO_OUTPUT],
])("a box with %s", async (_case, text, shownStatus, said) => {
  await render(box(text, shownStatus))
  expect(scroller()).toHaveTextContent(said)
  expect(heightOf(scroller())).toBe(linesHeight(1, DEFAULT_SCALE))
})

test.each<[string, number | undefined, string]>([
  ["the lines it holds above those it shows", undefined, LINES_ABOVE],
  ["the lines printed before those it shows, where the server counted them", PRINTED_IN_ALL, EARLIER_LINES],
])("a running box's status line counts %s", async (_case, printedLines, said) => {
  await render(box(lines(MANY_LINES), RUNNING, { printedLines }))
  expect(status()).toHaveTextContent(new RegExp(said))
})

test("a running box's status line says it runs and for how long, and an ended box's how it ended", async () => {
  const { rerender } = await render(<OutputBox text={FILTERED} status={{ ...RUNNING, since: Date.now() }} cap={COARSE_BOX_LINES} />)
  expect(status()).toHaveTextContent(/^Running · \d+:\d{2}$/)
  expect(screen.queryByTestId("output-box-copy")).toBeNull()
  await rerender(box(FILTERED, ENDED))
  expect(status()).toHaveTextContent(new RegExp(ENDED_LABEL))
  expect(screen.queryByTestId("output-box-clock")).toBeNull()
})

test.each<[string, boolean, string]>([
  ["the result", false, `${FILTERED}\n`],
  ["all it printed", true, RAW],
])("an ended box copies %s exactly as the command gave it, its last newline too", async (_case, switched, copied) => {
  await render(box(`${FILTERED}\n`, ENDED, { raw: RAW }))
  if (switched) await fireEvent.press(screen.getByTestId("output-box-raw"))
  await fireEvent.press(screen.getByTestId("output-box-copy"))
  expect(setStringAsync).toHaveBeenCalledWith(copied)
})

test("an ended box switches to all the command printed", async () => {
  await render(box(FILTERED, ENDED, { raw: RAW }))
  expect(scroller()).toHaveTextContent(FILTERED)
  await fireEvent.press(screen.getByTestId("output-box-raw"))
  expect(screen.getByTestId("output-box-raw")).toBeChecked()
  expect(scroller()).toHaveTextContent(/^test a \.\.\. ok\s+test b \.\.\. ok\s+1 passed$/)
})

test("a running box offers no raw switch, and an ended one only where the result leaves something out", async () => {
  const { rerender } = await render(box(FILTERED, RUNNING, { raw: RAW }))
  expect(screen.queryByTestId("output-box-raw")).toBeNull()
  await rerender(box(FILTERED, ENDED))
  expect(screen.queryByTestId("output-box-raw")).toBeNull()
})

test.each<[string, string]>([
  ["drag", "scrollBeginDrag"],
  ["fling", "momentumScrollBegin"],
])("a %s back pauses the box under a pill, and Resume follows its end again", async (_case, gesture) => {
  await render(box(lines(MANY_LINES), RUNNING))
  await fireEvent(scroller(), gesture)
  await scrollBack()
  expect(pill()).toHaveTextContent(new RegExp(PAUSED))
  expect(status()).not.toHaveTextContent(new RegExp(LINES_ABOVE))
  await fireEvent.press(screen.getByRole("button", { name: RESUME }))
  expect(pill()).toBeNull()
})

test("a paused box holds the lines the reader is on while the tail rolls over, and shows the latest once resumed", async () => {
  const { rerender } = await render(box(lines(MANY_LINES), RUNNING))
  await fireEvent(scroller(), "scrollBeginDrag")
  await scrollBack()
  await rerender(box(lines(MANY_LINES, 2), RUNNING))
  expect(scroller()).toHaveTextContent(/^line 1\s/)
  await fireEvent.press(screen.getByRole("button", { name: RESUME }))
  expect(scroller()).toHaveTextContent(/^line 2\s/)
})

test("scrolling back to the end by hand resumes a paused box", async () => {
  await render(box(lines(MANY_LINES), RUNNING))
  await fireEvent(scroller(), "scrollBeginDrag")
  await scrollBack()
  await fireEvent.scroll(scroller(), { nativeEvent: AT_THE_END })
  expect(pill()).toBeNull()
})

test("a scroll the box did not get from the reader never pauses it: before any drag, or once a drag and its fling ended", async () => {
  await render(box(lines(MANY_LINES), RUNNING))
  await scrollBack()
  expect(pill()).toBeNull()
  await fireEvent(scroller(), "scrollBeginDrag")
  await fireEvent(scroller(), "scrollEndDrag")
  await fireEvent(scroller(), "momentumScrollBegin")
  await fireEvent(scroller(), "momentumScrollEnd")
  await scrollBack()
  expect(pill()).toBeNull()
})

test("a box that ends while paused drops the pause, shows the result, and a later scroll does not pause it", async () => {
  const { rerender } = await render(box(lines(MANY_LINES), RUNNING))
  await fireEvent(scroller(), "scrollBeginDrag")
  await scrollBack()
  await rerender(box(FILTERED, ENDED))
  expect(pill()).toBeNull()
  expect(scroller()).toHaveTextContent(FILTERED)
  await scrollBack()
  expect(pill()).toBeNull()
})
