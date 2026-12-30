import { afterEach, expect, jest, mock, spyOn, test } from "bun:test"

import { DEFAULT_FONT_SIZE } from "@/terminal/font-size"
import type { PlacedMark } from "@/terminal/link"
import { renderService } from "#web/terminal/measure"
import { openTerminalSession, type TerminalSession, type TerminalSessionHost } from "#web/terminal/session"
import { LONG_PRESS_MS, type Point } from "#web/terminal/touch"
import { FakeObserver, fakeIntersections, restoreIntersections } from "#web/test/intersection"

const OPTIONS = { fontSize: DEFAULT_FONT_SIZE, predict: "always" } as const
const encoder = new TextEncoder()
const sessions: TerminalSession[] = []
const SCHEME_QUERY = "\x1b[?996n"
const DARK_REPORT = "\x1b[?997;1n"
const LIGHT_REPORT = "\x1b[?997;2n"
const REPORTS_ON = "\x1b[?1;2031h"
const REPORTS_OFF = "\x1b[?2031;1l"
const COLOUR_QUERIES = "\x1b]10;?\x07\x1b]11;?\x07"
const WHITE = "ffff/ffff/ffff"
const INK = "0a0a/0a0a/0a0a"
const BLACK = "0000/0000/0000"
const RIS = "\x1bc"

function open(overrides: Partial<TerminalSessionHost>, options: Partial<Parameters<typeof openTerminalSession>[1]> = {}) {
  const element = document.body.appendChild(document.createElement("div"))
  const noop = () => undefined
  const session = openTerminalSession(element, { ...OPTIONS, ...options }, {
    input: noop, rtt: () => null, resize: noop, fontSizeSettled: noop, controlHeld: noop,
    title: noop, bell: noop, notify: noop, progress: noop, clipboard: noop, cwd: noop,
    openUrl: noop, openFile: noop, ...overrides,
  })
  sessions.push(session)
  return session
}

function draw(session: TerminalSession, output: string, marks: PlacedMark[] = []) {
  return new Promise<void>((done) => session.write(encoder.encode(output), done, marks))
}

function firstLine(session: TerminalSession) {
  return session.xterm.buffer.active.getLine(0)?.translateToString(true)
}

afterEach(() => {
  for (const session of sessions.splice(0)) {
    const element = session.xterm.element?.parentElement
    session.dispose()
    element?.remove()
  }
})

const HIDDEN_OUTPUT = "written while hidden"

const nextFrame = () => new Promise<void>((done) => requestAnimationFrame(() => done()))

test("a hidden terminal draws no rows when its selection changes, and draws them as it shows", async () => {
  fakeIntersections()
  try {
    const session = open({})
    const rows = session.xterm.element!.querySelector(".xterm-rows")!
    FakeObserver.reportWithin(document.body, false)
    await draw(session, HIDDEN_OUTPUT)
    session.xterm.selectAll()
    await nextFrame()
    expect(rows.textContent).not.toContain(HIDDEN_OUTPUT)
    FakeObserver.reportWithin(document.body, true)
    await nextFrame()
    expect(rows.textContent).toContain(HIDDEN_OUTPUT)
  } finally {
    restoreIntersections()
  }
})

test("a terminal closed before its reset ran draws nothing more", async () => {
  const session = open({})
  await draw(session, HIDDEN_OUTPUT)
  session.reset()
  session.dispose()
  const frames = spyOn(window, "requestAnimationFrame")
  try {
    await draw(session, "")
    expect(frames).not.toHaveBeenCalled()
  } finally {
    frames.mockRestore()
  }
})

test("the element gets a stacking context, so what the page draws after it covers xterm's layers", () => {
  expect(open({}).xterm.element?.parentElement?.style.isolation).toBe("isolate")
})

test("the key row and the keyboard consume the same Control latch", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input })
  session.press("Control")
  session.xterm.input("c", true)
  session.xterm.input("c", true)
  await draw(session, "\x1b[?1h")
  session.press("Control")
  session.press("ArrowUp")
  session.press("ArrowUp")
  expect(input.mock.calls).toEqual([["\x03", false], ["c", false], ["\x1b[1;5A", false], ["\x1bOA", false]])
})

test("Alt holds for one key, alone or with Control, and tells the host", () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const altHeld = mock()
  const session = open({ input, altHeld })
  session.press("Alt")
  session.xterm.input("b", true)
  session.xterm.input("b", true)
  session.press("Alt")
  session.press("Control")
  session.xterm.input("c", true)
  session.press("Alt")
  session.press("Escape")
  session.press("Alt")
  session.press("PageUp")
  expect(input.mock.calls).toEqual([["\x1bb", false], ["b", false], ["\x1b\x03", false], ["\x1b\x1b", false], ["\x1b[5;3~", false]])
  expect(altHeld.mock.calls.slice(0, 2)).toEqual([[true, false], [false, false]])
})

test("Fn holds for one key, follows the cursor key mode, and tells the host", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const fnHeld = mock()
  const session = open({ input, fnHeld })
  session.press("Fn")
  session.xterm.input("w", true)
  session.xterm.input("w", true)
  await draw(session, "\x1b[?1h")
  session.press("Fn")
  session.press("Control")
  session.xterm.input("s", true)
  session.press("Fn")
  session.press("Fn")
  session.xterm.input("1", true)
  expect(input.mock.calls).toEqual([["\x1b[A", false], ["w", false], ["\x1bOB", false], ["1", false]])
  expect(fnHeld.mock.calls.slice(0, 2)).toEqual([[true, false], [false, false]])
})

test("a lock holds a latch, held or not, across keys until pressed or locked again, and a reset lets it go", () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const controlHeld = mock()
  const session = open({ input, controlHeld })
  session.lock("Control")
  session.type("c")
  session.press("ArrowLeft")
  session.press("Alt")
  session.type("d")
  session.type("d")
  session.press("Control")
  session.type("c")
  session.lock("Control")
  session.lock("Control")
  session.type("c")
  session.press("Control")
  session.lock("Control")
  session.type("c")
  session.type("c")
  session.reset()
  session.type("c")
  expect(input.mock.calls).toEqual([
    ["\x03", false], ["\x1b[1;5D", false], ["\x1b\x04", false], ["\x04", false], ["c", false], ["c", false], ["\x03", false], ["\x03", false], ["c", false],
  ])
  expect(controlHeld.mock.calls.slice(0, 2)).toEqual([[true, true], [false, false]])
})

test("typed text takes the latches as the keyboard's does", () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input })
  session.press("Alt")
  session.type("-")
  session.type("/")
  expect(input.mock.calls).toEqual([["\x1b-", false], ["/", false]])
})

test("the keyboard field asks for no suggestions or corrections", () => {
  const field = open({}).xterm.textarea
  expect(["autocomplete", "autocapitalize", "autocorrect", "spellcheck"].map((name) => field?.getAttribute(name))).toEqual(["off", "off", "off", "false"])
})

const KEYBOARD_APP_KEY = 229
const SHIFT_KEY = 16
const KEY_DOWN = "keydown"
const SHIFT_DOWN = "shift"
const FIELD_TIMER = "timer"
const DELETE_STEP = "delete"

type KeyboardAppStep = string | { select: number }

/** Plays what a keyboard app does: keydown 229, xterm's field timer running, a selection of the
 * field's last characters, and text or a delete landing in the field with its input events. */
async function typeAsKeyboardApp(field: HTMLTextAreaElement, steps: KeyboardAppStep[]) {
  for (const step of [...steps, FIELD_TIMER]) {
    if (typeof step === "object") field.setSelectionRange(field.value.length - step.select, field.value.length)
    else if (step === KEY_DOWN || step === SHIFT_DOWN) {
      field.dispatchEvent(new KeyboardEvent("keydown", { keyCode: step === KEY_DOWN ? KEYBOARD_APP_KEY : SHIFT_KEY, bubbles: true }))
    } else if (step === FIELD_TIMER) await new Promise((resolve) => setTimeout(resolve, 0))
    else {
      const deleting = step === DELETE_STEP
      const init = { inputType: deleting ? "deleteContentBackward" : "insertText", data: deleting ? null : step, bubbles: true, composed: true }
      field.dispatchEvent(new InputEvent("beforeinput", init))
      const start = field.selectionStart === field.selectionEnd && deleting ? field.selectionStart - 1 : field.selectionStart
      field.value = field.value.slice(0, start) + (deleting ? "" : step) + field.value.slice(field.selectionEnd)
      field.dispatchEvent(new InputEvent("input", init))
    }
  }
}

test.each<[string, KeyboardAppStep[], string[]]>([
  ["a key whose text lands after xterm reads the field is typed", [KEY_DOWN, FIELD_TIMER, "a"], ["a"]],
  ["keys faster than the field are typed once each", [KEY_DOWN, KEY_DOWN, KEY_DOWN, "a", "b", "c"], ["a", "b", "c"]],
  ["a delete from a keyboard app erases one character", [KEY_DOWN, "a", KEY_DOWN, FIELD_TIMER, DELETE_STEP], ["a", "\x7f"]],
  ["a key typed with Shift held is typed", [KEY_DOWN, "a", SHIFT_DOWN, KEY_DOWN, "B"], ["a", "B"]],
  ["a suggestion that replaces letters erases each one it selected", [KEY_DOWN, "recieve", { select: 4 }, KEY_DOWN, DELETE_STEP, KEY_DOWN, "eive "], ["recieve", "\x7f\x7f\x7f\x7f", "eive "]],
])("%s", async (_, steps, typed) => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input }, { keyboardAppKeys: true })
  await typeAsKeyboardApp(session.xterm.textarea!, steps)
  expect(input.mock.calls).toEqual(typed.map((data) => [data, false]))
})

test.each([
  ["the web's default leaves a keyboard app's keydown to xterm and its key handler", false, [KEYBOARD_APP_KEY]],
  ["keyboardAppKeys keeps a keyboard app's keydown from xterm", true, []],
])("%s", async (_, keyboardAppKeys, seen) => {
  const session = open({}, { keyboardAppKeys })
  const handler = mock((_event: KeyboardEvent) => true)
  session.xterm.attachCustomKeyEventHandler(handler)
  await typeAsKeyboardApp(session.xterm.textarea!, [KEY_DOWN])
  expect(handler.mock.calls.map(([event]) => event.keyCode)).toEqual(seen)
})

test("write passes terminal signals to the host before acknowledging drawn output", async () => {
  const title = mock()
  const clipboard = mock()
  const session = open({ title, clipboard })
  await draw(session, "\x1b]2;test title\x07\x1b]52;c;aGVsbG8=\x07")
  expect(title).toHaveBeenCalledWith("test title")
  expect(clipboard).toHaveBeenCalledWith("hello", "osc")
})

test("only input confirmed by the current stream enables the prediction overlay", async () => {
  const pending = Promise.withResolvers<number>()
  let seq = 0
  const session = open({ input: (data) => data === "old" ? pending.promise : ++seq })
  const decorate = spyOn(session.xterm, "registerDecoration")
  session.xterm.input("old", true)
  session.reset()
  pending.resolve(99)
  await pending.promise
  session.xterm.input("a", true)
  expect(decorate).not.toHaveBeenCalled()
  await draw(session, "a")
  await new Promise<void>((done) => session.mark({ kind: "echoed", seq }, done))
  session.xterm.input("b", true)
  expect(decorate).toHaveBeenCalledTimes(1)
  expect(session.xterm.buffer.active.getLine(0)?.translateToString(true)).toBe("a")
})

const BELL = "\x07"
const COPY_OLD = "\x1b]52;c;b2xk\x07"
const COPY_NEW = "\x1b]52;c;bmV3\x07"
const NOTIFY = "\x1b]9;done\x07"
const CLEAR_LINE = "\r\x1b[2K"

test("a reset waits for the writes before it, so their output never draws over the new stream", async () => {
  const session = open({})
  session.write(encoder.encode("old"), () => undefined)
  session.reset()
  await draw(session, "new")
  expect(firstLine(session)).toBe("new")
})

test("after a reset, the replay copies, rings and notifies nothing until its live mark", async () => {
  const bell = mock()
  const notify = mock()
  const clipboard = mock()
  const session = open({ bell, notify, clipboard })
  session.reset()
  const replay = BELL + NOTIFY + COPY_OLD
  await draw(session, replay + BELL + COPY_NEW, [{ at: replay.length, mark: { kind: "live" } }])
  expect(bell).toHaveBeenCalledTimes(1)
  expect(notify).not.toHaveBeenCalled()
  expect(clipboard.mock.calls).toEqual([["new", "osc"]])
})

const CLIPBOARD = "copied"
const QUERY_BEL = "\x1b]52;c;?\x07"
const QUERY_ST = "\x1b]52;c;?\x1b\\"
const ANSWER = `\x1b]52;c;${btoa(CLIPBOARD)}`

/** Runs every pending promise job. */
const settled = () => new Promise((done) => setTimeout(done))

test.each([
  ["BEL", [QUERY_BEL], `${ANSWER}\x07`],
  ["ST", [QUERY_ST], `${ANSWER}\x1b\\`],
  ["ST in a write of its own", [QUERY_ST.slice(0, -1), QUERY_ST.slice(-1)], `${ANSWER}\x1b\\`],
])("a live clipboard query ended with %s is answered with the same end", async (_, writes, answer) => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const clipboardRead = mock(async (_targets: string) => CLIPBOARD)
  const session = open({ input, clipboardRead })
  await Promise.all(writes.map((output) => draw(session, output)))
  await settled()
  expect(clipboardRead.mock.calls).toEqual([["c"]])
  expect(input.mock.calls).toEqual([[answer, false]])
})

test("a replayed clipboard query reads nothing, and one the host refuses is left unanswered", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const clipboardRead = mock(async (): Promise<string | null> => null)
  const session = open({ input, clipboardRead })
  session.reset()
  await draw(session, QUERY_BEL)
  await new Promise<void>((done) => session.mark({ kind: "live" }, done))
  await draw(session, QUERY_BEL)
  await settled()
  expect(clipboardRead).toHaveBeenCalledTimes(1)
  expect(input).not.toHaveBeenCalled()
})

test("an answer read after a reset stays out of the new stream", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const read = Promise.withResolvers<string | null>()
  const session = open({ input, clipboardRead: () => read.promise })
  await draw(session, QUERY_BEL)
  session.reset()
  read.resolve(CLIPBOARD)
  await settled()
  expect(input).not.toHaveBeenCalled()
})

test("without a host that reads the clipboard, a query goes unanswered", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input })
  await draw(session, QUERY_BEL)
  await settled()
  expect(input).not.toHaveBeenCalled()
})

const ADVERTISES = { advertisesClipboard: true }

test.each([
  ["BEL", QUERY_BEL, "\x1b]52;c;\x07"],
  ["ST", QUERY_ST, "\x1b]52;c;\x1b\\"],
])("where the clipboard is advertised, a read the host refuses ended with %s is answered empty", async (_, query, answer) => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input, clipboardRead: async () => null }, ADVERTISES)
  session.reset()
  await draw(session, query)
  await new Promise<void>((done) => session.mark({ kind: "live" }, done))
  await draw(session, query)
  await settled()
  expect(input.mock.calls).toEqual([[answer, false]])
})

const CAPABILITY_QUERY_MS = "\x1bP+q4D73\x1b\\"
/** `\E]52;%p1%s;%p2%s\007`, as terminfo source writes it, in hex. */
const MS_VALUE = "5C455D35323B25703125733B25703225735C303037"
const MS_ANSWER = `\x1bP1+r4D73=${MS_VALUE}\x1b\\`

test.each([
  ["Ms is reported as OSC 52", CAPABILITY_QUERY_MS, MS_ANSWER],
  ["Ms in lower case hex is reported with its name as asked", "\x1bP+q4d73\x1b\\", `\x1bP1+r4d73=${MS_VALUE}\x1b\\`],
  ["another name is reported missing", "\x1bP+q5463\x1b\\", "\x1bP0+r5463\x1b\\"],
  ["each of several names is answered in a DCS of its own", "\x1bP+q5463;4D73\x1b\\", `\x1bP0+r5463\x1b\\${MS_ANSWER}`],
  ["a name that is not hex is skipped", "\x1bP+qMs;4D73\x1b\\", MS_ANSWER],
])("where the clipboard is advertised, XTGETTCAP: %s", async (_, query, answer) => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  await draw(open({ input }, ADVERTISES), query)
  expect(input.mock.calls).toEqual([[answer, false]])
})

test("Neovim decodes the Ms answer to an OSC 52 copy", () => {
  // runtime/lua/vim/termcap.lua (Neovim 0.10 and 0.11) and runtime/plugin/osc52.lua's `^\027%]52` check.
  const [, name, value] = /^\x1bP1\+r([0-9A-F]+)=([0-9A-F]+)\x1b\\$/.exec(MS_ANSWER)!
  const decode = (hex: string) => String.fromCharCode(...hex.match(/../g)!.map((byte) => parseInt(byte, 16)))
  const sequence = decode(value!).replaceAll("\\E", "\x1b").replace(/%p\d/g, "").replace(/\\(\d+)/g, (_, code) => String.fromCharCode(Number(code)))
  expect([decode(name!), sequence]).toEqual(["Ms", "\x1b]52;%s;%s\x07"])
})

test("XTGETTCAP goes unanswered on the web, and while replaying where the clipboard is advertised", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  await draw(open({ input }), CAPABILITY_QUERY_MS)
  const session = open({ input }, ADVERTISES)
  session.reset()
  await draw(session, CAPABILITY_QUERY_MS)
  expect(input).not.toHaveBeenCalled()
})

const DEVICE_ATTRIBUTES = "\x1b[c"

test("a replay answers none of its queries, and the live output after it does", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input })
  session.reset()
  await draw(session, DEVICE_ATTRIBUTES)
  const replayed = input.mock.calls.length
  await new Promise<void>((done) => session.mark({ kind: "live" }, done))
  await draw(session, DEVICE_ATTRIBUTES)
  expect(replayed).toBe(0)
  expect(input).toHaveBeenCalledTimes(1)
})

test("a replay answers the queries after an answering mark, and still rings no bell", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const bell = mock()
  const session = open({ input, bell })
  session.reset()
  const replay = DEVICE_ATTRIBUTES + SCHEME_QUERY
  await draw(session, replay + DEVICE_ATTRIBUTES + BELL, [{ at: replay.length, mark: { kind: "answering" } }])

  expect(input).toHaveBeenCalledTimes(1)
  expect(bell).not.toHaveBeenCalled()
})

test("a reset stops answering a replay's queries until its next answering mark", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input })
  session.reset()
  await new Promise<void>((done) => session.mark({ kind: "answering" }, done))
  session.reset()
  await draw(session, SCHEME_QUERY + DEVICE_ATTRIBUTES)

  expect(input).not.toHaveBeenCalled()
})

test("a live mark on its own lets the output after it ring", async () => {
  const bell = mock()
  const session = open({ bell })
  session.reset()
  await draw(session, BELL)
  await new Promise<void>((done) => session.mark({ kind: "live" }, done))
  await draw(session, BELL)
  expect(bell).toHaveBeenCalledTimes(1)
})

test("the scheme answer bypasses a held modifier and follows the current appearance", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input }, { appearance: "light" })
  session.press("Alt")
  await draw(session, SCHEME_QUERY)
  session.setAppearance("dark")
  await draw(session, SCHEME_QUERY)
  session.xterm.input("a", true)
  expect(input.mock.calls).toEqual([[LIGHT_REPORT, false], [DARK_REPORT, false], ["\x1ba", false]])
})

test.each([
  ["private cursor position", "\x1b[?6n", ["\x1b[?1;1R"]],
  ["cursor position", "\x1b[6n", ["\x1b[1;1R"]],
  ["scheme query with an extra parameter", "\x1b[?996;1n", []],
] satisfies [string, string, string[]][])("a live %s request falls through to xterm", async (_, query, expected) => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  await draw(open({ input }), query)
  expect(input.mock.calls.map(([reply]) => reply)).toEqual(expected)
})

test("a replay reports the current appearance once it goes live, then only subscribed changes", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input })
  session.reset()
  await draw(session, REPORTS_ON + SCHEME_QUERY)
  session.setAppearance("light")
  expect(session.xterm.modes.applicationCursorKeysMode).toBe(true)
  expect(input).not.toHaveBeenCalled()
  await new Promise<void>((done) => session.mark({ kind: "live" }, done))
  expect(input.mock.calls).toEqual([[LIGHT_REPORT, false]])
  session.setAppearance("dark")
  session.setAppearance("dark")
  await draw(session, REPORTS_OFF)
  session.setAppearance("light")
  expect(session.xterm.modes.applicationCursorKeysMode).toBe(false)
  expect(input.mock.calls).toEqual([[LIGHT_REPORT, false], [DARK_REPORT, false]])
})

test("a live RIS stops appearance reports", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input })
  await draw(session, REPORTS_ON)
  session.setAppearance("light")
  await draw(session, RIS)
  session.setAppearance("dark")
  expect(input.mock.calls).toEqual([[LIGHT_REPORT, false]])
})

test("a reset forgets subscriptions from writes already queued", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input })
  session.write(encoder.encode(REPORTS_ON), () => undefined)
  session.reset()
  await new Promise<void>((done) => session.mark({ kind: "live" }, done))
  session.setAppearance("light")
  expect(input).not.toHaveBeenCalled()
})

test("foreground and background queries read the applied theme and return to xterm defaults", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input })
  expect(session.xterm.options.theme).toEqual({})
  session.setAppearance("light")
  await draw(session, COLOUR_QUERIES)
  session.setAppearance("dark")
  await draw(session, COLOUR_QUERIES)
  expect(session.xterm.options.theme).toEqual({})
  expect(input.mock.calls.map(([reply]) => reply)).toEqual([
    `\x1b]10;rgb:${INK}\x1b\\`, `\x1b]11;rgb:${WHITE}\x1b\\`,
    `\x1b]10;rgb:${WHITE}\x1b\\`, `\x1b]11;rgb:${BLACK}\x1b\\`,
  ])
})

test.each([
  ["light", 4.5, "dark", 1],
  ["dark", 1, "light", 4.5],
] as const)("%s terminals apply the contrast ratio at startup and on switch", (appearance, initial, next, switched) => {
  const session = open({}, { appearance })
  expect(session.xterm.options.minimumContrastRatio).toBe(initial)
  session.setAppearance(next)
  expect(session.xterm.options.minimumContrastRatio).toBe(switched)
})

test("a live mark written before a reset does not end the next replay", async () => {
  const bell = mock()
  const session = open({ bell })
  session.write(encoder.encode(""), () => undefined, [{ at: 0, mark: { kind: "live" } }])
  session.reset()
  await draw(session, BELL)
  expect(bell).not.toHaveBeenCalled()
})

const CELL_WIDTH = 10
const CELL_HEIGHT = 20
const SWIPE_FROM: Point = { x: 200, y: 30 }
/** Two steps of a line's height and a pixel to the left. */
const SWIPED_LEFT: Point = { x: SWIPE_FROM.x - 2 * CELL_HEIGHT - 1, y: SWIPE_FROM.y }
const SWIPED_RIGHT: Point = { x: SWIPE_FROM.x + 2 * CELL_HEIGHT + 1, y: SWIPE_FROM.y }
const SIDEWAYS = { touchScrollsSideways: true }
const WHEEL_REPORTS = "\x1b[?1000h"
const SGR_REPORTS = "\x1b[?1006h"
const SGR_PIXEL_REPORTS = "\x1b[?1016h"
const ALTERNATE_SCREEN = "\x1b[?1049h"
const APPLICATION_CURSOR = "\x1b[?1h"

/** Gives the screen the cell size a browser would measure, which the test page leaves at zero. */
function measure(session: TerminalSession) {
  const css = renderService(session.xterm).dimensions!.css
  Object.assign(css.cell, { width: CELL_WIDTH, height: CELL_HEIGHT })
  Object.assign(css.canvas, { width: session.xterm.cols * CELL_WIDTH, height: session.xterm.rows * CELL_HEIGHT })
}

function swipe(session: TerminalSession, to: Point) {
  const element = session.xterm.element!.parentElement!
  const touches = (point: Point) => [new Touch({ identifier: 0, target: element, clientX: point.x, clientY: point.y })]
  element.dispatchEvent(new TouchEvent("touchstart", { touches: touches(SWIPE_FROM), cancelable: true }))
  element.dispatchEvent(new TouchEvent("touchmove", { touches: touches(to), cancelable: true }))
  element.dispatchEvent(new TouchEvent("touchend", { touches: [], cancelable: true }))
}

test.each<[string, string, Point, [string, boolean]]>([
  ["SGR wheel right as the finger goes left", WHEEL_REPORTS + SGR_REPORTS, SWIPED_LEFT, ["\x1b[<67;16;2M", false]],
  ["SGR wheel left as the finger goes right", WHEEL_REPORTS + SGR_REPORTS, SWIPED_RIGHT, ["\x1b[<66;25;2M", false]],
  ["SGR pixel wheel right at the finger's pixel", WHEEL_REPORTS + SGR_PIXEL_REPORTS, SWIPED_LEFT, ["\x1b[<67;159;30M", false]],
  ["default encoded wheel right", WHEEL_REPORTS, SWIPED_LEFT, ["\x1b[Mc0\"", true]],
  ["Right arrow on the alternate screen", ALTERNATE_SCREEN, SWIPED_LEFT, ["\x1b[C", false]],
  ["Left arrow on the alternate screen", ALTERNATE_SCREEN, SWIPED_RIGHT, ["\x1b[D", false]],
  ["application Right arrow on the alternate screen", ALTERNATE_SCREEN + APPLICATION_CURSOR, SWIPED_LEFT, ["\x1bOC", false]],
])("a sideways swipe sends %s, once a step", async (_, modes, to, sent) => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input }, SIDEWAYS)
  measure(session)
  await draw(session, modes)
  swipe(session, to)
  expect(input.mock.calls).toEqual([sent, sent])
})

test.each([
  ["on the normal screen without mouse reports", SIDEWAYS, ""],
  ["without the option", {}, WHEEL_REPORTS + SGR_REPORTS],
  ["on the alternate screen without the option", {}, ALTERNATE_SCREEN],
])("a sideways swipe sends nothing %s", async (_, options, modes) => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input }, options)
  measure(session)
  await draw(session, modes)
  swipe(session, SWIPED_LEFT)
  expect(input).not.toHaveBeenCalled()
})

test.each([
  ["an echo mark judges the prediction against the screen at its place in the write", 1, 1],
  ["an echo mark past the output that cleared the echo judges it wrong", "a".length + CLEAR_LINE.length, 0],
])("%s", async (_, at, decorations) => {
  let seq = 0
  const session = open({ input: () => ++seq })
  const decorate = spyOn(session.xterm, "registerDecoration")
  session.xterm.input("a", true)
  await draw(session, "a" + CLEAR_LINE, [{ at, mark: { kind: "echoed", seq } }])
  session.xterm.input("b", true)
  expect(decorate).toHaveBeenCalledTimes(decorations)
})

/** A finger held on `at` until it selects the word there, then lifted. */
function longPress(session: TerminalSession, at: Point) {
  const element = session.xterm.element!.parentElement!
  element.dispatchEvent(new TouchEvent("touchstart", { touches: [new Touch({ identifier: 0, target: element, clientX: at.x, clientY: at.y })], cancelable: true }))
  jest.advanceTimersByTime(LONG_PRESS_MS)
  element.dispatchEvent(new TouchEvent("touchend", { touches: [], cancelable: true }))
}

test("a long press tells of its selection again after a clear, on the word it selected before", async () => {
  const session = open({}, { touchSelects: true })
  measure(session)
  await draw(session, "word42")
  const told = mock()
  session.onSelectionChange(told)
  jest.useFakeTimers()
  try {
    longPress(session, { x: 2 * CELL_WIDTH, y: CELL_HEIGHT / 2 })
    session.xterm.clearSelection()
    told.mockClear()
    longPress(session, { x: 2 * CELL_WIDTH, y: CELL_HEIGHT / 2 })
  } finally {
    jest.useRealTimers()
  }
  expect(session.xterm.getSelection()).toBe("word42")
  expect(told).toHaveBeenCalled()
})

const X10_REPORTS = "\x1b[?9h"
const DRAG_REPORTS = "\x1b[?1002h"
const ANY_REPORTS = "\x1b[?1003h"
/** The third cell of the first row, and the sixth of the second. */
const PRESSED_AT: Point = { x: 2 * CELL_WIDTH + 1, y: CELL_HEIGHT / 2 }
const DRAGGED_TO: Point = { x: 5 * CELL_WIDTH + 1, y: 1.5 * CELL_HEIGHT }
const SGR_PRESS = "\x1b[<0;3;1M"
const SGR_DRAG = "\x1b[<32;6;2M"
const SGR_RELEASE = "\x1b[<0;6;2m"
const X10_PRESS = "\x1b[M #!"
const X10_DRAG = "\x1b[M@&\""
const X10_RELEASE = "\x1b[M#&\""

/** A finger held on `PRESSED_AT` past a long press, dragged to `DRAGGED_TO` and on within its cell, then lifted. */
function pressAndDrag(session: TerminalSession) {
  const element = session.xterm.element!.parentElement!
  const touches = (point: Point) => [new Touch({ identifier: 0, target: element, clientX: point.x, clientY: point.y })]
  jest.useFakeTimers()
  try {
    element.dispatchEvent(new TouchEvent("touchstart", { touches: touches(PRESSED_AT), cancelable: true }))
    jest.advanceTimersByTime(LONG_PRESS_MS)
    element.dispatchEvent(new TouchEvent("touchmove", { touches: touches(DRAGGED_TO), cancelable: true }))
    element.dispatchEvent(new TouchEvent("touchmove", { touches: touches({ x: DRAGGED_TO.x + 1, y: DRAGGED_TO.y }), cancelable: true }))
    element.dispatchEvent(new TouchEvent("touchend", { touches: [], cancelable: true }))
  } finally {
    jest.useRealTimers()
  }
}

test.each<[string, string, [string, boolean][]]>([
  ["SGR drag reports", DRAG_REPORTS + SGR_REPORTS, [[SGR_PRESS, false], [SGR_DRAG, false], [SGR_RELEASE, false]]],
  ["SGR any-motion reports", ANY_REPORTS + SGR_REPORTS, [[SGR_PRESS, false], [SGR_DRAG, false], [SGR_RELEASE, false]]],
  ["default encoded drag reports", DRAG_REPORTS, [[X10_PRESS, true], [X10_DRAG, true], [X10_RELEASE, true]]],
  ["press and release reports, without the drag", WHEEL_REPORTS + SGR_REPORTS, [[SGR_PRESS, false], [SGR_RELEASE, false]]],
  ["X10 reports, only the press", X10_REPORTS, [[X10_PRESS, true]]],
])("a long press and drag in a program that takes the mouse sends %s, and selects nothing", async (_, modes, sent) => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const longPressed = mock()
  const session = open({ input, longPressed }, { touchSelects: true })
  measure(session)
  await draw(session, `${WORD}\r\n${WORD}${modes}`)
  session.xterm.select(0, 0, WORD.length)
  pressAndDrag(session)
  expect(input.mock.calls).toEqual(sent)
  expect(longPressed).toHaveBeenCalledTimes(1)
  expect(session.xterm.getSelection()).toBe("")
})

test("a long press without mouse reports selects the word, and tells the program nothing", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const longPressed = mock()
  const session = open({ input, longPressed }, { touchSelects: true })
  measure(session)
  await draw(session, WORD)
  pressAndDrag(session)
  expect(input).not.toHaveBeenCalled()
  expect(longPressed).toHaveBeenCalledTimes(1)
  expect(session.xterm.getSelection()).toStartWith(WORD)
})

test("on the web, a long press sends a program that takes the mouse nothing", async () => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input })
  measure(session)
  await draw(session, DRAG_REPORTS + SGR_REPORTS)
  pressAndDrag(session)
  expect(input).not.toHaveBeenCalled()
})

const FOCUS_REPORTS = "\x1b[?1004h"
const FOCUS_OUT = "\x1b[O"

test.each([
  ["a resting finger keeps xterm's field focused, and no program hears of a blur", true, true, true],
  ["with no finger down, the field loses the focus", true, false, false],
  ["on the web, a resting finger leaves the focus to the browser", false, true, false],
])("%s", async (_, touchSelects, resting, kept) => {
  const input = mock<TerminalSessionHost["input"]>(() => null)
  const session = open({ input }, { touchSelects })
  await draw(session, FOCUS_REPORTS)
  const field = session.xterm.textarea!
  field.focus()
  input.mockClear()
  const element = session.xterm.element!.parentElement!
  if (resting) element.dispatchEvent(new TouchEvent("touchstart", { touches: [new Touch({ identifier: 0, target: element, clientX: 0, clientY: 0 })], cancelable: true }))
  field.blur()
  expect(document.activeElement === field).toBe(kept)
  expect(input.mock.calls.some(([data]) => data === FOCUS_OUT)).toBe(!kept)
})

const WIDE = 414
const NARROW = 314
const TALL = 200
const SHORT = 140
const WORD = "word42"

/** Opens a session in an element the test resizes, running the refit a browser's resize observer would. */
function fitted(options: Partial<Parameters<typeof openTerminalSession>[1]>) {
  let refit: () => void = () => undefined
  const observer = spyOn(globalThis, "ResizeObserver").mockImplementation(((callback: () => void) => {
    refit = callback
    return { observe: () => undefined, disconnect: () => undefined }
  }) as never)
  const session = open({}, options)
  observer.mockRestore()
  const element = session.xterm.element!.parentElement!
  session.xterm.element!.style.padding = "0px"
  const resize = (width: number, height: number) => {
    Object.assign(element.style, { width: `${width}px`, height: `${height}px` })
    Object.defineProperties(element, { clientWidth: { configurable: true, value: width }, clientHeight: { configurable: true, value: height } })
    measure(session)
    refit()
  }
  resize(WIDE, TALL)
  return { session, resize }
}

test.each([
  ["new rows keep a touch selection on the same cells", { touchSelects: true }, WIDE, WORD],
  ["new columns leave a touch selection cleared", { touchSelects: true }, NARROW, ""],
  ["on the web, new rows clear the selection", {}, WIDE, ""],
])("%s", async (_, options, width, selected) => {
  const { session, resize } = fitted(options)
  await draw(session, `first\r\n${WORD} abc\r\nthird`)
  session.xterm.select(0, 1, WORD.length)
  const told: string[] = []
  session.onSelectionChange(() => told.push(session.xterm.getSelection()))
  resize(width, SHORT)
  expect(session.xterm.getSelection()).toBe(selected)
  expect(told.at(-1)).toBe(selected)
})

test("new rows keep a touch selection on its line as they trim the top of a full scrollback", async () => {
  const { session, resize } = fitted({ touchSelects: true })
  const lines = Array.from({ length: session.xterm.options.scrollback! + session.xterm.rows }, (_, line) => `line${line}`)
  await draw(session, lines.join("\r\n"))
  const buffer = session.xterm.buffer.active
  const row = buffer.baseY + 1
  const text = buffer.getLine(row)!.translateToString(true)
  session.xterm.select(0, row, text.length)
  resize(WIDE, SHORT)
  expect(session.xterm.getSelection()).toBe(text)
})
