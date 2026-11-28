import { describe, expect, test } from "bun:test"

import { emptySession, reduce } from "@/chat/reducer"
import type { ChatEvent, ChatSession } from "@/chat/types"
import { nodeIdSchema } from "@/lib/node"
import type { SheetCell, SheetOutput } from "@/media/schema"
import { foldChanges, writingTurn, type ChangedCell } from "./changes"

const SESSION = "s"
const OTHER_SESSION = "other"
const CWD = "/project"
const PATH = `${CWD}/budget.xlsx`
const COPY = `${CWD}/budget (copy).xlsx`
const OTHER_BOOK = `${CWD}/other.xlsx`
const OTHER_NODE = nodeIdSchema.parse("n".repeat(43))
const [V0, V1, V2, V3] = ["0", "1", "2", "3"].map((digit) => digit.repeat(64))
const EARLY = 1_000
const LATE = 2_000

function output(fields: Partial<SheetOutput> = {}): SheetOutput {
  return { action: "set", path: PATH, media: { sha256: V1, bytes: 10 }, before_media: { sha256: V0, bytes: 10 }, sheets: ["Q1"], text: "", ...fields }
}

function cell(address: string, kind: SheetCell["kind"], input: string, value: SheetCell["value"], before?: SheetCell["before"], sheet = "Q1"): SheetCell {
  return { sheet, cell: address, kind, input, value, ...(before ? { before } : {}) }
}

function sheetCall(made: SheetOutput): object {
  return { server: "sheet", tool: made.action, input: {}, status: "success", hosted: { tool: "sheet", effect: "mutating", output: { Sheet: made } } }
}

const progress = (id: string, index: number, call: object): ChatEvent => ({
  type: "structured",
  notification: { sessionId: SESSION, runId: 1, event: { type: "code_progress", id, index, call } as never },
})

/** A turn of its own prompt whose one `code` call made `outputs`, in order. */
function codeTurn(prompt: string, outputs: SheetOutput[]): ChatEvent[] {
  const call = `${prompt}:code`
  return [
    { type: "turn-started", promptId: prompt },
    { type: "update", update: { sessionUpdate: "tool_call", toolCallId: call, title: "", status: "in_progress", _meta: { caudra: { toolName: "code" } } } },
    ...outputs.map((made, index) => progress(call, index, sheetCall(made))),
    { type: "turn-ended", promptId: prompt, stopReason: "end_turn", error: null },
  ]
}

/** A turn whose batch ran one snippet, which made `outputs`, in order. */
function batchTurn(prompt: string, outputs: SheetOutput[]): ChatEvent[] {
  const batch = `${prompt}:batch`
  const snippet = { tool: "code", effect: "isolated", summary: "Raise the rent", status: "Running" }
  return [
    { type: "turn-started", promptId: prompt },
    { type: "update", update: { sessionUpdate: "tool_call", toolCallId: batch, title: "", status: "in_progress", _meta: { caudra: { toolName: "batch" } } } },
    { type: "structured", notification: { sessionId: SESSION, runId: 1, event: { type: "batch_progress", id: batch, index: 0, entry: snippet } as never } },
    ...outputs.map((made, index) => progress(`${batch}:0`, index, sheetCall(made))),
    { type: "turn-ended", promptId: prompt, stopReason: "end_turn", error: null },
  ]
}

function session(events: ChatEvent[], id = SESSION, now: number | null = null): ChatSession {
  return { ...reduce(emptySession(SESSION, CWD), events, now), id }
}

describe("writingTurn", () => {
  test("is the latest turn that wrote the workbook, with what its calls wrote in the order they ran, snippets in batches too", () => {
    const writes = session([
      ...codeTurn("p1", [output()]),
      ...batchTurn("p2", [output({ before_media: { sha256: V1, bytes: 10 }, media: { sha256: V2, bytes: 10 } }), output({ action: "read", media: { sha256: V2, bytes: 10 } }), output({ path: OTHER_BOOK }), output({ before_media: { sha256: V2, bytes: 10 }, media: { sha256: V3, bytes: 10 } })]),
      ...codeTurn("p3", [output({ path: OTHER_BOOK })]),
    ])
    const found = writingTurn({ [SESSION]: writes }, { path: PATH }, SESSION, null)
    expect(found?.turn).toBe(writes.turns.order[1])
    expect(found?.outputs.map((made) => made.media.sha256)).toEqual([V2, V3])
  })

  test("a pinned version shows the turn of the call that left it, up to that call", () => {
    const writes = session([...codeTurn("p1", [output()]), ...codeTurn("p2", [output({ media: { sha256: V2, bytes: 10 } }), output({ media: { sha256: V3, bytes: 10 } })])])
    expect(writingTurn({ [SESSION]: writes }, { path: PATH }, SESSION, V2)?.outputs.map((made) => made.media.sha256)).toEqual([V2])
    expect(writingTurn({ [SESSION]: writes }, { path: PATH }, SESSION, V1)?.turn).toBe(writes.turns.order[0])
    expect(writingTurn({ [SESSION]: writes }, { path: PATH }, SESSION, V0)).toBeNull()
  })

  test("the session of the view wins over a later turn elsewhere, and without one the latest turn of any session does", () => {
    const own = session(codeTurn("p1", [output()]), SESSION, EARLY)
    const other = session(codeTurn("p1", [output({ media: { sha256: V2, bytes: 10 } })]), OTHER_SESSION, LATE)
    const sessions = { [SESSION]: own, [OTHER_SESSION]: other }
    expect(writingTurn(sessions, { path: PATH }, SESSION, null)).toMatchObject({ session: SESSION, at: EARLY })
    expect(writingTurn(sessions, { path: PATH }, null, null)).toMatchObject({ session: OTHER_SESSION, at: LATE })
    expect(writingTurn({ [SESSION]: session(codeTurn("p1", [output({ path: OTHER_BOOK })])), [OTHER_SESSION]: other }, { path: PATH }, SESSION, null)?.session).toBe(OTHER_SESSION)
  })

  test("a session on another machine writes files of its own", () => {
    const remote = { ...session(codeTurn("p1", [output()])), node: OTHER_NODE }
    expect(writingTurn({ [SESSION]: remote }, { path: PATH }, SESSION, null)).toBeNull()
    expect(writingTurn({ [SESSION]: remote }, { path: PATH, node: OTHER_NODE }, SESSION, null)?.session).toBe(SESSION)
  })

  test("a write that went to a copy leaves the original to earlier turns", () => {
    const writes = session([...codeTurn("p1", [output()]), ...codeTurn("p2", [output({ path: COPY, copied_from: PATH, media: { sha256: V2, bytes: 10 } })])])
    expect(writingTurn({ [SESSION]: writes }, { path: PATH }, SESSION, null)?.turn).toBe(writes.turns.order[0])
    expect(writingTurn({ [SESSION]: writes }, { path: COPY }, SESSION, null)?.turn).toBe(writes.turns.order[1])
  })
})

describe("foldChanges", () => {
  const typed = (address: string, before: string, after: string): ChangedCell => ({
    sheet: "Q1",
    cell: address,
    kind: "content",
    before: { input: before, shown: before },
    after: { input: after, value: Number(after) },
    values: null,
  })

  test("a cell written twice goes from what it held before the first write to what the last left", () => {
    const folded = foldChanges([
      output({ changed: [cell("A1", "content", "5", 5, { input: "1", shown: "1" }), cell("A2", "content", "8", 8, { input: "2", shown: "2" })] }),
      output({ changed: [cell("A1", "content", "7", 7, { input: "5", shown: "5" })] }),
    ])
    expect(folded).toEqual({ cells: [typed("A1", "1", "7"), typed("A2", "2", "8")], formats: [], more: 0 })
  })

  test.each<[string, SheetCell[]]>([
    ["a cell typed into, then cleared", [cell("A1", "content", "5", 5), cell("A1", "content", "", null, { input: "5", shown: "5" })]],
    ["a cell changed, then changed back", [cell("A1", "content", "5", 5, { input: "1", shown: "1" }), cell("A1", "content", "1", 1, { input: "5", shown: "5" })]],
    [
      "a formula whose value moved and came back, as its format shows it",
      [cell("B1", "value", "=A1*2", 2880, { input: "=A1*2", shown: "1,440.00" }), cell("B1", "value", "=A1*2", 1440, { input: "=A1*2", shown: "2,880.00" })],
    ],
    ["a percentage that came back", [cell("C1", "value", "=A1/10", 0.2, { input: "=A1/10", shown: "12%" }), cell("C1", "value", "=A1/10", 0.12, { input: "=A1/10", shown: "20%" })]],
  ])("%s nets to no change", (_name, changed) => {
    expect(foldChanges(changed.map((made) => output({ changed: [made] }))).cells).toEqual([])
  })

  test("a formula shows its value before and after where they differ", () => {
    const folded = foldChanges([
      output({ changed: [cell("B1", "value", "=A1*2", 2880, { input: "=A1*2", shown: "1,440.00" }), cell("B2", "content", "=A1*3", 4320, { input: "=A1", shown: "1,440.00" })] }),
      output({ changed: [cell("B3", "content", "=1/0", null, { input: "=A1", shown: "1,440.00" })] }),
    ])
    expect(folded.cells).toEqual([
      { sheet: "Q1", cell: "B1", kind: "value", before: { input: "=A1*2", shown: "1,440.00" }, after: { input: "=A1*2", value: 2880 }, values: { before: "1,440.00", after: "2880" } },
      { sheet: "Q1", cell: "B2", kind: "content", before: { input: "=A1", shown: "1,440.00" }, after: { input: "=A1*3", value: 4320 }, values: { before: "1,440.00", after: "4320" } },
      { sheet: "Q1", cell: "B3", kind: "content", before: { input: "=A1", shown: "1,440.00" }, after: { input: "=1/0", value: null }, values: { before: "1,440.00", after: "" } },
    ])
  })

  test("a formula error is the value it shows", () => {
    const [failing] = foldChanges([output({ changed: [{ ...cell("B3", "content", "=1/0", null, { input: "=A1", shown: "5" }), error: "#DIV/0!" }] })]).cells
    expect(failing.after).toEqual({ input: "=1/0", value: null, error: "#DIV/0!" })
    expect(failing.values).toEqual({ before: "5", after: "#DIV/0!" })
  })

  test("formatting alone counts once per sheet, around the cells it changed", () => {
    const folded = foldChanges([
      output({ changed: [cell("A1", "format", "5", 5, { input: "5", shown: "5" }), cell("C3", "format", "", null), cell("B2", "format", "x", "x", { input: "x", shown: "x" }, "Q2")] }),
      output({ changed: [cell("A1", "format", "5", 5, { input: "5", shown: "5.00" })] }),
    ])
    expect(folded).toEqual({ cells: [], formats: [{ sheet: "Q1", count: 2, range: "A1:C3" }, { sheet: "Q2", count: 1, range: "B2" }], more: 0 })
  })

  test("a cell typed into and formatted lists as typed", () => {
    const folded = foldChanges([output({ changed: [cell("A1", "format", "", null)] }), output({ changed: [cell("A1", "content", "5", 5)] })])
    expect(folded.cells.map(({ cell: address, kind }) => [address, kind])).toEqual([["A1", "content"]])
    expect(folded.formats).toEqual([])
  })

  test("past the limit, the list counts the cells it leaves out with the ones the calls did not list", () => {
    const changed = ["A1", "A2", "A3"].map((address) => cell(address, "content", "1", 1))
    const folded = foldChanges([output({ changed, more: 4 }), output({ more: 1 })], 2)
    expect(folded.cells.map(({ cell: address }) => address)).toEqual(["A1", "A2"])
    expect(folded.more).toBe(6)
  })

  test("a copy's cells change from the original's", () => {
    const folded = foldChanges([output({ path: COPY, copied_from: PATH, changed: [cell("A1", "content", "2", 2, { input: "1", shown: "1" })] })])
    expect(folded.cells).toEqual([typed("A1", "1", "2")])
  })
})
