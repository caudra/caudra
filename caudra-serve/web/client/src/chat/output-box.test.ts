import { readFileSync } from "node:fs"

import { describe, expect, test } from "bun:test"

import type { ToolOutput } from "@/acp/structured"
import {
  aboveText,
  BOX_LINES,
  backgroundRun,
  boxCap,
  boxedHeader,
  boxText,
  COARSE_BOX_LINES,
  commandEnding,
  endedText,
  endingText,
  formatClock,
  grownLines,
  lineBand,
  lineCount,
  NESTED_BOX_LINES,
  OVERSCAN_LINES,
  WINDOW_CHUNK_LINES,
  WINDOWED_FROM_LINES,
  widestLine,
  printedText,
  ranFor,
  readerText,
  roomPieces,
  shellRawText,
  shellResultText,
} from "@/chat/output-box"
import { emptySession } from "@/chat/reducer"
import { taskEnding } from "@/chat/shell-view"
import { BOXED_CLOCK, headerOf } from "@/chat/tools/model"
import type { ChatSession, Execution, ToolCallState } from "@/chat/types"
import { runAt } from "@/test/transcript"

const SHELL_FIXTURE = JSON.parse(readFileSync(new URL("../../../src/chat/fixtures/structured/body-shell.json", import.meta.url), "utf8"))
const SHELL: Extract<ToolOutput, { Shell: unknown }>["Shell"] = SHELL_FIXTURE.output.Shell
const TAIL = "tail line\n"
const CONTENT = "full text so far"
const CALL_ID = "call-1"
const TASK_ID = "shell-1"
const LANE = "child-1"
const BOX_HEIGHT = 12
const PRINTED_LINES = 1_040
const RED = "\u001b[31m"
const RESET = "\u001b[0m"
const TITLE = "\u001b]0;title\u0007"
const TITLE_ST = "\u001b]2;title\u001b\\"
const TITLE_ONE_BYTE_ST = "\u001b]2;title\u009c"
const DEVICE_STRING_ONE_BYTE_ST = "\u001bPq#0\u009c"
const ASCII_CHARSET = "\u001b(B"
const KEYPAD = "\u001b="
const ONE_BYTE_CSI = "\u009b1m"
const FILTERED = "compiling 3 crates\ntest result: FAILED. 27 passed; 1 failed\nerror: test failed, to rerun pass `--lib`"

function call(fields: Partial<ToolCallState>): ToolCallState {
  return { title: "make", toolName: "shell", kind: "execute", ...runAt("in_progress"), content: [], rawInput: null, rawOutput: null, subagentId: null, ...fields }
}

const text = (value: string) => ({ type: "content" as const, content: { type: "text" as const, text: value } })

describe("how many lines a box shows", () => {
  test.each<[string, number, number, number, number]>([
    ["an empty box keeps a line for saying so", 0, BOX_LINES, 0, 1],
    ["it grows to what it holds", 1, BOX_LINES, 5, 5],
    ["it grows no further than its cap", 5, BOX_LINES, 40, BOX_LINES],
    ["it never gets shorter", 9, BOX_LINES, 2, 9],
    ["at its cap it stays", BOX_LINES, BOX_LINES, 1, BOX_LINES],
  ])("%s", (_, shown, cap, lines, grown) => {
    expect(grownLines(shown, cap, lines)).toBe(grown)
  })

  test("grows a whole line at a time, never back, over a stream of tails", () => {
    let shown = 0
    const seen: number[] = []
    for (const lines of [0, 1, 3, 2, 7, 14, 5, 40, 1]) seen.push((shown = grownLines(shown, BOX_LINES, lines)))
    expect(seen).toEqual([1, 1, 3, 3, 7, 12, 12, 12, 12])
  })

  test.each<[string, boolean, boolean, number]>([
    ["a fine pointer", false, false, BOX_LINES],
    ["a finger", false, true, COARSE_BOX_LINES],
    ["under a batch", true, false, NESTED_BOX_LINES],
    ["under a batch, with a finger", true, true, NESTED_BOX_LINES],
  ])("caps at its lines under %s", (_, nested, coarse, cap) => {
    expect(boxCap(nested, coarse)).toBe(cap)
  })
})

describe("which lines a box draws", () => {
  const LONG = WINDOWED_FROM_LINES * 10

  test.each<[string, number, boolean]>([
    ["a short result", WINDOWED_FROM_LINES - 1, true],
    ["a long command while it runs", LONG, false],
  ])("draws all of %s", (_, total, ended) => {
    expect(lineBand(total, ended, null, BOX_LINES)).toBeNull()
  })

  test("a long result draws its end until the reader scrolls", () => {
    expect(lineBand(LONG, true, null, BOX_LINES)).toEqual({ start: Math.floor((LONG - BOX_LINES) / WINDOW_CHUNK_LINES) * WINDOW_CHUNK_LINES - OVERSCAN_LINES, end: LONG })
  })

  test("then the lines around those in view, which hold still while the reader scrolls within a chunk", () => {
    const at = (first: number) => lineBand(LONG, true, { first, fit: BOX_LINES }, BOX_LINES)
    const band = at(WINDOW_CHUNK_LINES * 3)

    expect(band).toEqual({ start: WINDOW_CHUNK_LINES * 3 - OVERSCAN_LINES, end: WINDOW_CHUNK_LINES * 4 + BOX_LINES + OVERSCAN_LINES })
    expect(at(WINDOW_CHUNK_LINES * 4 - 1)).toEqual(band)
    expect(at(0)!.start).toBe(0)
  })

  test.each<[string, string[], number]>([
    ["no lines", [], 0],
    ["the longest line", ["ab", "abcdef", "abc"], 6],
    ["a tab to its next stop", ["a\tb", "abcdefgh"], 9],
  ])("a long result is as wide as %s", (_, shown, columns) => {
    expect(widestLine(shown)).toBe(columns)
  })

  test("leaves room for the lines it does not draw in pieces that end where a chunk ends", () => {
    const from = WINDOW_CHUNK_LINES - OVERSCAN_LINES
    const to = WINDOW_CHUNK_LINES * 3 + OVERSCAN_LINES
    expect(roomPieces(from, to)).toEqual([
      { at: from, lines: OVERSCAN_LINES },
      { at: WINDOW_CHUNK_LINES, lines: WINDOW_CHUNK_LINES },
      { at: WINDOW_CHUNK_LINES * 2, lines: WINDOW_CHUNK_LINES },
      { at: WINDOW_CHUNK_LINES * 3, lines: OVERSCAN_LINES },
    ])
    expect(roomPieces(from, from)).toEqual([])
  })
})

describe("what a box draws", () => {
  test.each<[string, string, string, number]>([
    ["nothing", "", "", 0],
    ["one line", "one\n", "one", 1],
    ["lines without a last newline", "a\nb", "a\nb", 2],
    ["a blank line it printed", "a\n\n", "a\n", 2],
    ["colour and a title, which it leaves out", `${TITLE}${RED}red${RESET}\nplain\n`, "red\nplain", 2],
    ["a title ended by ST, a charset, a keypad mode and a one-byte CSI", `${TITLE_ST}${ASCII_CHARSET}a${KEYPAD}b${ONE_BYTE_CSI}c\n`, "abc", 1],
    ["a title and a device string ended by the one-byte ST, before what it printed", `${TITLE_ONE_BYTE_ST}a\n${DEVICE_STRING_ONE_BYTE_ST}b\n`, "a\nb", 2],
  ])("%s", (_, printed, shown, lines) => {
    expect(boxText(printed)).toBe(shown)
    expect(lineCount(boxText(printed))).toBe(lines)
  })

  test.each<[string, number, number | undefined, string | null]>([
    ["no more than it shows", 10, undefined, null],
    ["fewer than its height", 4, undefined, null],
    ["one more than it shows", 13, undefined, "↑ 1 line above"],
    ["more than it shows", 40, undefined, "↑ 28 lines above"],
    ["every line before them, where it knows how many there are", 40, PRINTED_LINES, "↑ 1028 earlier lines"],
    ["one line before them", 13, 13, "↑ 1 earlier line"],
    ["none where all it printed shows", 4, 4, null],
  ])("a box of twelve lines holding lines says of %s", (_, held, printed, said) => {
    expect(aboveText(held, BOX_HEIGHT, printed)).toBe(said)
  })

  test.each<[number, string]>([
    [0, "0:00"],
    [12_400, "0:12"],
    [754_000, "12:34"],
    [3_723_000, "1:02:03"],
  ])("a clock at %d ms reads %s", (ms, shown) => {
    expect(formatClock(ms)).toBe(shown)
  })

  test.each<[string, number | null, number | undefined, string | null]>([
    ["its result's time", 1_200, 5_000, "1.2s"],
    ["its call's time where it has no result", null, 5_000, "5.0s"],
    ["nothing of a time under a second", 40, undefined, null],
    ["nothing where neither says", null, undefined, null],
  ])("an ended command shows %s", (_, resultMs, callMs, said) => {
    expect(ranFor(resultMs === null ? null : { Shell: { ...SHELL, duration_ms: resultMs } }, callMs)).toBe(said)
  })

  test("a running call shows its tail, else what its updates carry", () => {
    expect(printedText(call({ tail: TAIL, content: [text(CONTENT)] }))).toBe(TAIL)
    expect(printedText(call({ content: [text(CONTENT)] }))).toBe(CONTENT)
    expect(printedText(call({}))).toBe("")
  })

  test("an ended call shows what the server filtered its output to without the model's framing, else all it printed", () => {
    const ended = (output: ToolOutput) => call({ ...runAt("completed"), tail: TAIL, structured: { output } })
    const shell = (fields: Partial<typeof SHELL>): ToolOutput => ({ Shell: { ...SHELL, ...fields } })
    expect(endedText(ended({ Shell: SHELL }), { Shell: SHELL })).toBe(FILTERED)
    expect(endedText(ended(shell({ filter: null })), shell({ filter: null }))).toBe(`${SHELL.stdout}${SHELL.stderr}`)
    expect(shellResultText({ ...SHELL, filter: null, stdout: "no newline", stderr: "err" })).toBe("no newline\nerr")
  })

  test("an ended call without a shell result prefers what its last update said over the tail it printed", () => {
    const said = `stdout tail:\n${CONTENT}\nstderr tail:\n\n\n[shell status: exit code 0]`
    expect(endedText(call({ ...runAt("completed"), tail: TAIL, content: [text(said)] }), null)).toBe(CONTENT)
    expect(endedText(call({ ...runAt("completed"), tail: TAIL, rawOutput: CONTENT }), null)).toBe(CONTENT)
    expect(endedText(call({ ...runAt("completed"), tail: TAIL }), null)).toBe(TAIL)
  })

  test.each<[string, string, string]>([
    ["the streams' headings and the status line", SHELL.model_text, FILTERED],
    ["the count of redraws it collapsed", "stdout tail:\nok\n\nstderr tail:\n\n[3 progress redraws collapsed]\n\n[shell status: exit code 0]", "ok"],
    ["the filter's notice and the stderr heading", "ok\nstderr tail:\nboom\n[filtered: cargo, progress]\n\n[shell status: exit code 1]", "ok\nboom"],
    ["the stderr heading where the filter left only stderr", "stderr tail:\nboom\n[filtered: escapes]\n\n[shell status: exit code 1]", "boom"],
    ["what it says in place of no output", "Command exited with code 0 and produced no output.\n[2 progress redraws collapsed]\n\n[shell status: exit code 0]", ""],
    ["a status line of several parts", "stdout tail:\nok\nstderr tail:\n\n\n[shell status: timed out after 2m; output limit exceeded; signal 9]", "ok"],
    ["the status line of a run with its duration", "build complete\n[filtered: make]\n\n[shell status: exit code 0; took 3m12s]", "build complete"],
  ])("a reader reads the model's text without %s", (_, modelText, shown) => {
    expect(readerText(modelText)).toBe(shown)
  })

  test.each<[string, string, string]>([
    ["a heading it printed inside its stdout", "stdout tail:\nstdout tail:\nstderr tail:\nok\nstderr tail:\n\n\n[shell status: exit code 0]", "stdout tail:\nstderr tail:\nok"],
    ["notes in text the server did not frame", "stdout tail:\n[shell status: exit code 0]\n[filtered: make]\nCommand exited with code 0 and produced no output.", "stdout tail:\n[shell status: exit code 0]\n[filtered: make]\nCommand exited with code 0 and produced no output."],
    ["a task's own report", "Built 3 targets.\nstderr tail:\nnone", "Built 3 targets.\nstderr tail:\nnone"],
    ["the last line of text that reads like the filter's notice but has no status line", "build complete\n[filtered: make]", "build complete\n[filtered: make]"],
    ["a line that reads like what the server says in place of no output, without the status line", "Command exited with code 0 and produced no output.", "Command exited with code 0 and produced no output."],
    ["the newlines around text it does not frame", "\nstdout tail:\nok\nstderr tail:\n\n", "\nstdout tail:\nok\nstderr tail:\n\n"],
    ["a status line the server would not write", "ok\n[filtered: make]\n\n[shell status: fine]", "ok\n[filtered: make]\n\n[shell status: fine]"],
  ])("a reader keeps %s", (_, text, shown) => {
    expect(readerText(text)).toBe(shown)
  })

  test("a filtered result without stderr keeps a line of its own that reads like the stderr heading", () => {
    const modelText = "ok\nstderr tail:\nmore\n[filtered: cargo]\n\n[shell status: exit code 0]"
    expect(shellResultText({ ...SHELL, stderr: "", model_text: modelText })).toBe("ok\nstderr tail:\nmore")
    expect(shellResultText({ ...SHELL, stderr: "more\n", model_text: modelText })).toBe("ok\nmore")
  })

  test("raw output is there to switch to only where the server filtered it", () => {
    expect(shellRawText(SHELL)).toBe(`${SHELL.stdout}${SHELL.stderr}`)
    expect(shellRawText({ ...SHELL, filter: null })).toBeNull()
  })
})

describe("how a box says its command ended", () => {
  test.each<[string, ToolOutput | null, Execution, string]>([
    ["an exit of zero", { Shell: { ...SHELL, exit_code: 0 } }, "succeeded", "Exit 0"],
    ["a failing exit", { Shell: SHELL }, "failed", "Exit 101"],
    ["a signal", { Shell: { ...SHELL, exit_code: null, signal: 9 } }, "failed", "Signal 9"],
    ["a timeout", { Shell: { ...SHELL, timed_out: true } }, "failed", "Timed out"],
    ["no result", null, "cancelled", "Cancelled"],
  ])("%s", (_, output, execution, said) => {
    expect(commandEnding(output, execution)).toBe(said)
  })

  test("a header beside its box leaves its clock's column blank and its ending to the box", () => {
    const ended = call({ ...runAt("failed"), structured: { output: { Shell: SHELL } } })
    const parts = headerOf(ended)
    expect(parts.qualifier).toBe("Exit 101")
    expect(boxedHeader(parts)).toMatchObject({ qualifier: null, clock: parts.clock === null ? null : BOXED_CLOCK })
  })

  test("with how long it took, where known", () => {
    expect(endingText("Exit 0", "8.1s")).toBe("Exit 0 · 8.1s")
    expect(endingText("Exit 0", null)).toBe("Exit 0")
  })

  test.each<[string, Parameters<typeof taskEnding>[0], string]>([
    ["an exit", { sessionId: "s", taskId: TASK_ID, exitCode: 2, state: "failed" }, "Exit 2"],
    ["a signal", { sessionId: "s", taskId: TASK_ID, signal: 15, state: "cancelled" }, "Signal 15"],
    ["only a state", { sessionId: "s", taskId: TASK_ID, state: "completed" }, "Done"],
  ])("a background task by %s", (_, report, said) => {
    expect(taskEnding(report)).toBe(said)
  })
})

describe("a command its call moved to the background", () => {
  const session = (fields: Partial<ChatSession>): ChatSession => ({ ...emptySession("s", null), ...fields })
  const live = { invocationId: "i", toolCallId: CALL_ID, tail: TAIL, bytes: TAIL.length, lines: PRINTED_LINES }
  const report = { sessionId: "s", taskId: TASK_ID, toolCallId: CALL_ID, state: "completed", exitCode: 0, output: "all done\n" }
  const reported = { [`task:${TASK_ID}`]: { type: "task" as const, key: `task:${TASK_ID}`, task: report } }

  test("shows what its task prints while it runs, by the call that started it", () => {
    expect(backgroundRun(session({ taskOutputs: { [TASK_ID]: live } }), CALL_ID, null)).toEqual({ taskId: TASK_ID, running: true, text: TAIL, lines: PRINTED_LINES, report: null })
  })

  test("then its report, found by the call it names though no box saw it run", () => {
    expect(backgroundRun(session({ entities: reported }), CALL_ID, null)).toEqual({ taskId: TASK_ID, running: false, text: report.output, lines: undefined, report })
    expect(backgroundRun(session({ entities: reported }), "another-call", null)).toBeNull()
  })

  test("of a child's conversation, only by that child", () => {
    const child = session({ taskOutputs: { [TASK_ID]: { ...live, subagentId: LANE } } })
    expect(backgroundRun(child, CALL_ID, null)).toBeNull()
    expect(backgroundRun(child, CALL_ID, LANE)?.text).toBe(TAIL)
  })

  test("of a child's conversation that ended, by the report in that child's rows", () => {
    const lanes = { [LANE]: { shown: { entities: reported } } } as unknown as ChatSession["childConversations"]
    expect(backgroundRun(session({ childConversations: lanes }), CALL_ID, LANE)?.report).toBe(report)
    expect(backgroundRun(session({ childConversations: lanes }), CALL_ID, null)).toBeNull()
  })
})
