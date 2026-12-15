import { describe, expect, spyOn, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"

import type { ElicitationSchema } from "@agentclientprotocol/sdk"

import { FormCard, PermissionCard } from "#web/chat/ask-card"
import { brief, clipLines, clipText, COUNTED_LINES, SHOWN_CHARS, SHOWN_LINES, SUMMARY_CHARS } from "@/chat/budget"
import { sessionTitle, UNTITLED_SESSION } from "#web/chat/chat-pane"
import { lineDiff, MAX_DIFF_CHARS } from "@/chat/diff"
import { draftsOf, fieldsOf, submission } from "@/chat/form"
import { More } from "#web/chat/show-more"
import { BoundedText } from "#web/chat/show-more"
import { Diff, ToolContent } from "#web/chat/tool-content"
import { ToolView } from "#web/chat/tools/row"
import type { ToolCallState } from "@/chat/types"
import { LONE_SEAT, seated } from "#web/test/seat"
import { runAt } from "@/test/transcript"

const SHOW_MORE = 'data-testid="show-more"'
/** A page of markup around the shown text: headers, classes, the button. */
const MARKUP_SLACK = 6 * 1024
const HUGE_BYTES = 8 * 1024 * 1024
/** A write as big as an agent may send, of two-character lines. */
const HUGE_WRITE_LINES = 25 * 1024 * 1024
const LONG_LINE = 4 * 1024
const EMOJI = "\u{1F600}"
const CALL: ToolCallState = {
  title: "",
  toolName: null,
  kind: null,
  ...runAt("completed"),
  content: [],
  rawInput: null,
  rawOutput: null,
  subagentId: null,
}

/** Runs `run` and returns it with the longest string split while it ran. */
function longestSplit<T>(run: () => T): { result: T; longest: number } {
  const split = String.prototype.split
  let longest = 0
  String.prototype.split = function (this: string, ...args: unknown[]) {
    longest = Math.max(longest, this.length)
    return (split as (...rest: unknown[]) => string[]).apply(this, args)
  } as typeof split
  try {
    return { result: run(), longest }
  } finally {
    String.prototype.split = split
  }
}

const numbered = (count: number, length: number) =>
  Array.from({ length: count }, (_, index) => `${"y".repeat(length)}${index}`)

const manyLines = (count: number) => Array.from({ length: count }, (_, index) => `line ${index}`).join("\n")
const rowsOf = (markup: string) => markup.match(/data-kind="/g)?.length ?? 0

describe("a card's content budget", () => {
  test("a huge diff renders its first page of lines and says how many are left", () => {
    const markup = renderToStaticMarkup(<Diff path="big.txt" oldText={null} newText={manyLines(COUNTED_LINES)} />)

    expect(rowsOf(markup)).toBe(SHOWN_LINES)
    expect(markup).toContain(`(${COUNTED_LINES - SHOWN_LINES} more lines)`)
  })

  test("a huge output on one line renders a page of characters", () => {
    const markup = renderToStaticMarkup(
      <ToolContent content={{ type: "content", content: { type: "text", text: "x".repeat(HUGE_BYTES) } }} />
    )

    expect(markup.length).toBeLessThan(SHOWN_CHARS + MARKUP_SLACK)
    expect(markup).toContain("1 more line")
  })

  test("an approval for a huge write renders its diff and input within the budget", () => {
    const content = "y".repeat(HUGE_BYTES)
    const markup = renderToStaticMarkup(
      <PermissionCard
        ask={{
          kind: "permission",
          requestId: 1,
          toolCall: { toolCallId: "call", title: "Write", rawInput: { filePath: "big.txt", content } },
          options: [],
        }}
        answer={() => undefined}
      />
    )

    expect(markup.length).toBeLessThan(2 * SHOWN_CHARS + MARKUP_SLACK)
  })

  test("each page shows more, up to the whole text", () => {
    const text = manyLines(SHOWN_LINES * 2)

    expect(clipText(text, 1)).toEqual({ shown: manyLines(SHOWN_LINES), hidden: SHOWN_LINES, uncounted: false })
    expect(clipText(text, 2)).toEqual({ shown: text, hidden: 0, uncounted: false })
  })
})

describe("a diff's work", () => {
  test("a 50 MB write of short lines renders a page without splitting the write", () => {
    const write = "x\n".repeat(HUGE_WRITE_LINES)

    const { result: markup, longest } = longestSplit(() =>
      renderToStaticMarkup(<Diff path="big.txt" oldText={null} newText={write} />)
    )

    expect(rowsOf(markup)).toBe(SHOWN_LINES)
    expect(markup).toContain(`(more than ${COUNTED_LINES + 1 - SHOWN_LINES} lines)`)
    expect(longest).toBeLessThan(SHOWN_CHARS)
  })

  test("2,000 near-identical 4 KB lines render a page without comparing them", () => {
    const old = numbered(2000, LONG_LINE)
    const before = old.join("\n")
    const after = old.map((line, index) => (index === 1000 ? `${line}!` : line)).join("\n")
    const lookups = spyOn(Map.prototype, "get")

    const { total } = lineDiff(before, after)
    const looked = lookups.mock.calls.length
    lookups.mockRestore()
    const { result: markup, longest } = longestSplit(() =>
      renderToStaticMarkup(<Diff path="big.txt" oldText={before} newText={after} />)
    )

    expect(total).toBe(2 * old.length)
    expect(rowsOf(markup)).toBeGreaterThan(0)
    expect(rowsOf(markup)).toBeLessThanOrEqual(SHOWN_LINES)
    expect(markup).not.toContain('data-kind="same"')
    expect(longest).toBeLessThan(SHOWN_CHARS)
    expect(looked).toBe(0)
  })

  test("lines within the cap are compared as one number per distinct line", () => {
    const old = numbered(1000, 1000)
    const before = old.join("\n")
    const after = old.map((line, index) => (index === 500 ? `${line}!` : line)).join("\n")
    const lookups = spyOn(Map.prototype, "get")

    const { lines } = lineDiff(before, after)
    const looked = lookups.mock.calls.length
    lookups.mockRestore()

    const kinds = [...lines].map((line) => line.kind)
    expect(looked).toBe(2000)
    expect(kinds.filter((kind) => kind === "same").length).toBe(999)
    expect(kinds.filter((kind) => kind !== "same")).toEqual(["removed", "added"])
  })
})

describe("a degenerate diff's work", () => {
  test.each([
    ["no", ""],
    ["a one-line", "x"],
  ])("a write of line breaks over %s old file lists a page without splitting it", (_name, before) => {
    const after = "\n".repeat(MAX_DIFF_CHARS - 2)
    const rows = spyOn(Array.prototype, "push")

    const { result: listed, longest } = longestSplit(() => lineDiff(before, after))
    const built = rows.mock.calls.length
    rows.mockRestore()
    let read = 0
    const counted = {
      *[Symbol.iterator]() {
        for (const line of listed.lines) {
          read++
          yield line
        }
      },
    }
    const { shown } = clipLines({ ...listed, lines: counted }, 1)

    expect(longest).toBe(0)
    expect(built).toBe(0)
    expect(shown.length).toBe(SHOWN_LINES)
    expect(read).toBeLessThanOrEqual(SHOWN_LINES + 1)
  })
})

/** Runs `run` and returns it with how many times it looked for a string. */
function lookups<T>(run: () => T): { result: T; looked: number } {
  const search = spyOn(String.prototype, "indexOf")
  try {
    return { result: run(), looked: search.mock.calls.length }
  } finally {
    search.mockRestore()
  }
}

describe("counting what a page hides", () => {
  const past = "\n".repeat(3 * COUNTED_LINES)

  test("a text past the count says it hides more than it counted", () => {
    const { result: clipped, looked } = lookups(() => clipText(past, 1))
    const markup = renderToStaticMarkup(<BoundedText text={past} className="" />)

    expect(clipped).toEqual({ shown: "\n".repeat(SHOWN_LINES - 1), hidden: COUNTED_LINES, uncounted: true })
    expect(looked).toBeLessThan(2 * COUNTED_LINES)
    expect(markup).toContain(`(more than ${COUNTED_LINES} lines)`)
  })

  test("a listing past the count says it hides more than it counted", () => {
    const { result: listed, looked } = lookups(() => lineDiff("", past))

    expect(listed.uncounted).toBe(true)
    expect(listed.total).toBe(COUNTED_LINES + 1)
    expect(looked).toBeLessThan(2 * COUNTED_LINES)
    expect(clipLines(listed, 1)).toMatchObject({ hidden: COUNTED_LINES + 1 - SHOWN_LINES, uncounted: true })
  })

  describe("a listing whose pages pass where counting stopped", () => {
    const before = manyLines(SHOWN_LINES - 1)
    const after = "\n".repeat(3 * COUNTED_LINES)
    const lineCount = SHOWN_LINES - 1 + 3 * COUNTED_LINES
    const lastPage = Math.ceil(lineCount / SHOWN_LINES)
    const listed = lineDiff(before, after)
    const offered = (pages: number) => {
      const clipped = clipLines(listed, pages)
      const markup = renderToStaticMarkup(<More {...clipped} onMore={() => undefined} />)
      return { shown: clipped.shown.length, hidden: clipped.hidden, offered: markup.includes(SHOW_MORE) }
    }
    const capPage = Math.ceil(listed.total / SHOWN_LINES)

    test.each([capPage - 1, capPage, capPage + 1])("still offers more at page %d", (pages) => {
      const page = offered(pages)

      expect(listed.uncounted).toBe(true)
      expect(page.shown).toBe(SHOWN_LINES * pages)
      expect(page.hidden).toBeGreaterThanOrEqual(0)
      expect(page.offered).toBe(true)
    })

    test("offers more up to the last line and not after it", () => {
      expect(offered(lastPage - 1)).toMatchObject({ shown: SHOWN_LINES * (lastPage - 1), offered: true })
      expect(offered(lastPage)).toEqual({ shown: lineCount, hidden: 0, offered: false })
    })
  })
})

describe("a page cut", () => {
  test("never ends inside a character", () => {
    const kept = "a".repeat(SHOWN_CHARS - 1)
    const text = `${kept}${EMOJI}tail`

    expect(clipText(text, 1)).toEqual({ shown: kept, hidden: 1, uncounted: false })
    expect(clipLines({ lines: [{ text }], total: 1, uncounted: false }, 1).shown).toEqual([{ text: kept }])
    expect(brief(`${"b".repeat(SUMMARY_CHARS - 1)}${EMOJI}`)).toBe(`${"b".repeat(SUMMARY_CHARS - 1)}…`)
  })

  test("of a budget cuts each long line to its share, counting each cut line as hidden, and the next page holds more of it", () => {
    const budget = { lines: 3, chars: 25, lineChars: 10 }
    const lines = [{ text: "a".repeat(30) }, { text: "short" }, { text: "b".repeat(30) }, { text: "last" }]
    const listed = { lines, total: lines.length, uncounted: false }

    expect(clipLines(listed, 1, budget)).toEqual({ shown: [{ text: "a".repeat(10) }, { text: "short" }, { text: "b".repeat(8) }], hidden: 3, uncounted: false })
    expect(clipLines(listed, 2, budget).shown.map((line) => line.text.length)).toEqual([20, 5, 20, 2])
  })
})

describe("one-line summaries", () => {
  const huge = "c".repeat(HUGE_BYTES)

  test.each([
    ["title", { title: huge }],
    ["command", { title: "shell", toolName: "shell", rawInput: { command: huge } }],
  ])("a collapsed card shows the start of a huge %s", (_name, call) => {
    const markup = renderToStaticMarkup(
      <ToolView item={{ type: "tool", key: "t", id: "t", early: null, call: { ...CALL, ...call } }} />
    )

    expect(markup.length).toBeLessThan(SUMMARY_CHARS + MARKUP_SLACK)
    expect(markup).toContain("…")
  })

  test("an approval shows the start of a huge title", () => {
    const markup = renderToStaticMarkup(
      <PermissionCard
        ask={{ kind: "permission", requestId: 1, toolCall: { toolCallId: "call", title: huge }, options: [] }}
        answer={() => undefined}
      />
    )

    expect(markup.length).toBeLessThan(SUMMARY_CHARS + MARKUP_SLACK)
  })

  test.each([
    ["null", null, UNTITLED_SESSION],
    ["empty", "", UNTITLED_SESSION],
    ["short", "Explain the build", "Explain the build"],
    ["huge", huge, `${"c".repeat(SUMMARY_CHARS)}…`],
  ])("the header names a session with a %s title", (_label, title, shown) => {
    expect(sessionTitle({ title })).toBe(shown)
  })
})

describe("an ask's budget", () => {
  const huge = "d".repeat(HUGE_BYTES)
  /** A choice longer than a label shows, which the answer still carries whole. */
  const longChoice = "e".repeat(2 * SUMMARY_CHARS)

  test("an approval shows the start of each huge option name and of the path it writes", () => {
    const markup = renderToStaticMarkup(
      <PermissionCard
        ask={{
          kind: "permission",
          requestId: 1,
          toolCall: { toolCallId: "call", title: "Write", rawInput: { filePath: huge, content: "x" } },
          options: ["allow_once", "reject_once"].map((kind) => ({ optionId: kind, kind, name: huge })) as never,
        }}
        answer={() => undefined}
      />
    )

    expect(markup.length).toBeLessThan(SHOWN_CHARS + 3 * SUMMARY_CHARS + 2 * MARKUP_SLACK)
    expect(markup).toContain(`>${"d".repeat(SUMMARY_CHARS)}…</button>`)
  })

  test("a form shows a page of a huge question, description and label, and the start of a value", () => {
    const schema = {
      type: "object",
      properties: {
        pick: { type: "string", title: huge, description: huge, enum: [longChoice], default: longChoice },
        named: { type: "string", oneOf: [{ const: "kept", title: huge }] },
      },
    } as ElicitationSchema
    const fields = fieldsOf(schema)

    const markup = renderToStaticMarkup(
      seated(<FormCard ask={{ kind: "form", requestId: 1, message: huge, schema }} answer={() => undefined} seat={LONE_SEAT} />)
    )

    expect(markup.length).toBeLessThan(4 * SHOWN_CHARS + SUMMARY_CHARS + 2 * MARKUP_SLACK)
    expect(markup).toContain(`${"e".repeat(SUMMARY_CHARS)}…`)
    expect(submission(fields, draftsOf(fields))).toEqual({ content: { pick: longChoice } })
  })

  test("a form shows a long field title and option title whole", () => {
    const schema = {
      type: "object",
      properties: { named: { type: "string", title: longChoice, oneOf: [{ const: "kept", title: longChoice }] } },
    } as ElicitationSchema

    const markup = renderToStaticMarkup(
      seated(<FormCard ask={{ kind: "form", requestId: 1, message: "Pick", schema }} answer={() => undefined} seat={LONE_SEAT} />)
    )

    expect(markup.split(longChoice).length - 1).toBe(2)
    expect(markup).not.toContain("…")
  })

  test.each([
    ["one choice", "string"],
    ["many choices", "array"],
  ])("a form with a huge value as %s shows the start of its label, and answers it whole", (_name, type) => {
    const property =
      type === "string"
        ? { type: "string", enum: [huge], default: huge }
        : { type: "array", items: { type: "string", enum: [huge] }, default: [huge] }
    const schema = { type: "object", properties: { pick: property } } as ElicitationSchema
    const fields = fieldsOf(schema)

    const markup = renderToStaticMarkup(
      seated(<FormCard ask={{ kind: "form", requestId: 1, message: "Pick", schema }} answer={() => undefined} seat={LONE_SEAT} />)
    )

    expect(markup.length).toBeLessThan(SUMMARY_CHARS + MARKUP_SLACK)
    expect(submission(fields, draftsOf(fields))).toEqual({ content: { pick: type === "string" ? huge : [huge] } })
  })
})
