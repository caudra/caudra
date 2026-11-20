import { afterEach, expect, mock, spyOn, test } from "bun:test"

import { DEFAULT_FONT_SIZE } from "@/terminal/font-size"
import type { PlacedMark } from "@/terminal/link"
import { openTerminalSession, type TerminalSession, type TerminalSessionHost } from "#web/terminal/session"

const OPTIONS = { fontSize: DEFAULT_FONT_SIZE, predict: "always" } as const
const encoder = new TextEncoder()
const sessions: TerminalSession[] = []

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
  expect(altHeld.mock.calls.slice(0, 2)).toEqual([[true], [false]])
})

test("the keyboard field asks for no suggestions or corrections", () => {
  const field = open({}).xterm.textarea
  expect(["autocomplete", "autocapitalize", "autocorrect", "spellcheck"].map((name) => field?.getAttribute(name))).toEqual(["off", "off", "off", "false"])
})

const KEYBOARD_APP_KEY = 229
const KEY_DOWN = "keydown"
const FIELD_TIMER = "timer"
const DELETE_STEP = "delete"

/** Plays what a keyboard app does: keydown 229, xterm's field timer running, and text or a delete
 * landing in the field with its input event. */
async function typeAsKeyboardApp(field: HTMLTextAreaElement, steps: string[]) {
  for (const step of [...steps, FIELD_TIMER]) {
    if (step === KEY_DOWN) field.dispatchEvent(new KeyboardEvent("keydown", { keyCode: KEYBOARD_APP_KEY, bubbles: true }))
    else if (step === FIELD_TIMER) await new Promise((resolve) => setTimeout(resolve, 0))
    else {
      const deleting = step === DELETE_STEP
      field.value = deleting ? field.value.slice(0, -1) : field.value + step
      field.dispatchEvent(new InputEvent("input", { inputType: deleting ? "deleteContentBackward" : "insertText", data: deleting ? null : step, bubbles: true, composed: true }))
    }
  }
}

test.each([
  ["a key whose text lands after xterm reads the field is typed", [KEY_DOWN, FIELD_TIMER, "a"], ["a"]],
  ["keys faster than the field are typed once each", [KEY_DOWN, KEY_DOWN, KEY_DOWN, "a", "b", "c"], ["a", "b", "c"]],
  ["a delete from a keyboard app erases one character", [KEY_DOWN, "a", KEY_DOWN, FIELD_TIMER, DELETE_STEP], ["a", "\x7f"]],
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

test("a live mark on its own lets the output after it ring", async () => {
  const bell = mock()
  const session = open({ bell })
  session.reset()
  await draw(session, BELL)
  await new Promise<void>((done) => session.mark({ kind: "live" }, done))
  await draw(session, BELL)
  expect(bell).toHaveBeenCalledTimes(1)
})

test("a live mark written before a reset does not end the next replay", async () => {
  const bell = mock()
  const session = open({ bell })
  session.write(encoder.encode(""), () => undefined, [{ at: 0, mark: { kind: "live" } }])
  session.reset()
  await draw(session, BELL)
  expect(bell).not.toHaveBeenCalled()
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
