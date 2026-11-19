import { afterEach, expect, mock, spyOn, test } from "bun:test"

import { DEFAULT_FONT_SIZE } from "@/terminal/font-size"
import { openTerminalSession, type TerminalSession, type TerminalSessionHost } from "#web/terminal/session"

const OPTIONS = { fontSize: DEFAULT_FONT_SIZE, predict: "always" } as const
const encoder = new TextEncoder()
const sessions: TerminalSession[] = []

function open(overrides: Partial<TerminalSessionHost>) {
  const element = document.body.appendChild(document.createElement("div"))
  const noop = () => undefined
  const session = openTerminalSession(element, OPTIONS, {
    input: noop, rtt: () => null, resize: noop, fontSizeSettled: noop, controlHeld: noop,
    title: noop, bell: noop, notify: noop, progress: noop, clipboard: noop, cwd: noop,
    openUrl: noop, openFile: noop, ...overrides,
  })
  sessions.push(session)
  return session
}

function draw(session: TerminalSession, output: string) {
  return new Promise<void>((done) => session.write(encoder.encode(output), done))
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
  session.echoed(seq)
  session.xterm.input("b", true)
  expect(decorate).toHaveBeenCalledTimes(1)
  expect(session.xterm.buffer.active.getLine(0)?.translateToString(true)).toBe("a")
})
