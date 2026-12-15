import { expect, test } from "bun:test"

import {
  cleanText,
  clipboardAnswer,
  MAX_CLIPBOARD_BYTES,
  MAX_PROMPT_MARKS,
  OSC_BEL,
  OSC_KITTY_NOTIFY,
  OSC_NOTIFY,
  OSC_RXVT,
  OSC_ST,
  parseClipboard,
  parseClipboardQuery,
  parseCwd,
  parseNotification,
  parseProgress,
  parsePointer,
  parsePromptMark,
  PromptMarks,
} from "#web/terminal/osc"
import type { IMarker } from "@xterm/xterm"

const COPIED = "héllo, wörld"
const base64 = (text: string) => btoa(Array.from(new TextEncoder().encode(text), (byte) => String.fromCharCode(byte)).join(""))

test.each([
  ["4;1;42", { state: 1, percent: 42 }],
  ["4;2;250", { state: 2, percent: 100 }],
  ["4;3", { state: 3, percent: null }],
  ["4;4;", { state: 4, percent: null }],
  ["4;0", null],
  ["4;9;1", undefined],
  ["Build done", undefined],
])("OSC 9 %p reads as progress %p", (data, progress) => {
  expect(parseProgress(data)).toEqual(progress as ReturnType<typeof parseProgress>)
})

test.each([
  [OSC_NOTIFY, "Build done", { title: null, body: "Build done" }],
  [OSC_NOTIFY, "4;1;50", null],
  [OSC_RXVT, "notify;Tests;All 12 passed; none skipped", { title: "Tests", body: "All 12 passed; none skipped" }],
  [OSC_RXVT, "other;x", null],
  [OSC_KITTY_NOTIFY, "i=1:d=0;Deploy finished", { title: null, body: "Deploy finished" }],
  [OSC_KITTY_NOTIFY, "i=1:p=body;Ready", { title: null, body: "Ready" }],
  [OSC_KITTY_NOTIFY, "i=1:p=?;", null],
  [OSC_KITTY_NOTIFY, "no payload", null],
  [OSC_NOTIFY, "\u0007\u001b", null],
])("OSC %p %p notifies %p", (ident, data, notification) => {
  expect(parseNotification(ident, data)).toEqual(notification)
})

test.each([
  ["text for the clipboard", `c;${base64(COPIED)}`, COPIED],
  ["text with no target", `;${base64(COPIED)}`, COPIED],
  ["a query", "c;?", null],
  ["no data", "c;", null],
  ["data that is not base64", "c;not base64!", null],
  ["data past the clipboard limit", `c;${base64("a".repeat(MAX_CLIPBOARD_BYTES + 3))}`, null],
  ["data that is not UTF-8", `c;${btoa("\xff\xfe")}`, null],
  ["no targets", "no targets", null],
])("OSC 52 with %s copies what it carries, and a query copies nothing", (_label, data, text) => {
  expect(parseClipboard(data)).toBe(text)
})

test.each([
  ["c;?", "c"],
  [";?", ""],
  ["pc;?", "pc"],
  ["c;??", null],
  ["c;aGk=", null],
  ["x;?", null],
  ["?", null],
])("OSC 52 %p asks to read %p", (data, targets) => {
  expect(parseClipboardQuery(data)).toBe(targets)
})

test.each([
  [OSC_BEL, `\x1b]52;c;${base64(COPIED)}\x07`],
  [OSC_ST, `\x1b]52;c;${base64(COPIED)}\x1b\\`],
] as const)("the answer to a query ends with %p, as the query did", (terminator, answer) => {
  expect(clipboardAnswer("c", COPIED, terminator)).toBe(answer)
})

test("a clipboard too large for a copy goes unanswered", () => {
  expect(clipboardAnswer("c", "a".repeat(MAX_CLIPBOARD_BYTES + 1), OSC_BEL)).toBeNull()
})

test.each([
  ["file://box/home/me/my%20project", "/home/me/my project"],
  ["file:///tmp", "/tmp"],
  ["https://box/home", null],
  ["not a url", null],
])("OSC 7 %p reports %p", (data, cwd) => {
  expect(parseCwd(data)).toBe(cwd)
})

test.each([
  ["A", "input"],
  ["B", "input"],
  ["C", "command"],
  ["D;0", null],
  ["P;k=i", undefined],
])("OSC 133 %p leaves the shell at %p", (data, state) => {
  expect(parsePromptMark(data)).toBe(state as ReturnType<typeof parsePromptMark>)
})

test.each([
  ["pointer", "pointer"],
  ["=wait", "wait"],
  ["=hand2,zoom-in,text", "zoom-in"],
  ["", null],
  ["=", null],
  [">pointer", undefined],
  ["<", undefined],
  ["?pointer", undefined],
  ["hand2", undefined],
  ["url(evil.png)", undefined],
  ["pointer;", undefined],
])("OSC 22 %p sets the pointer to %p", (data, shape) => {
  expect(parsePointer(data)).toBe(shape as ReturnType<typeof parsePointer>)
})

test("a title loses its control characters and its excess", () => {
  expect(cleanText("\u001b]bad\u0007 vim — main.rs ", 6)).toBe("]bad v")
})

function marker(line: number): IMarker & { disposed: boolean } {
  const made = {
    id: line,
    line,
    disposed: false,
    get isDisposed() {
      return made.disposed
    },
    dispose: () => {
      made.disposed = true
    },
    onDispose: () => ({ dispose: () => undefined }),
  }
  return made
}

test("prompt marks jump to the prompt before and after a line, and forget the oldest", () => {
  const marks = new PromptMarks()
  const first = marker(0)
  marks.add(first)
  for (let line = 1; line <= MAX_PROMPT_MARKS; line++) marks.add(marker(line * 10))

  expect([marks.next(55, -1), marks.next(55, 1), marks.next(10, -1), first.disposed]).toEqual([50, 60, null, true])
})

test("a second mark on a prompt's line keeps the first", () => {
  const marks = new PromptMarks()
  const again = marker(3)
  marks.add(marker(3))
  marks.add(again)

  expect([again.disposed, marks.next(0, 1), marks.next(3, 1)]).toEqual([true, 3, null])
})
