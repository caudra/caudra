import { expect, test } from "bun:test"
import { emptyIntelHost, putDiagnostics } from "@/store/intel"
import { DEFAULT_FILTER, filterProblems, groupByPath, intelStatus, nextProblem, problemCounts, problems } from "./problems"
import type { Diagnostic, Diagnostics } from "@/intel/schema"

const MESSAGE = "missing ;"
const diagnostic = (line: number, severity: Diagnostic["severity"] = "error"): Diagnostic => ({ range: { start: { line, character: 4 }, end: { line, character: 4 } }, severity, message: MESSAGE, source: "syntax", code: "missing", exactness: "exact", provider: "graph" })
const report = (path: string, items: Diagnostic[]): Diagnostics => ({ path, items, scope: "disk", truncated: false })
const host = () => putDiagnostics(putDiagnostics({ ...emptyIntelHost(), phase: "connected" }, report("z.rs", [diagnostic(2)])), report("a.rs", [diagnostic(9, "warning"), diagnostic(1)]))

test("problem order is path then position and overlay diagnostics replace disk, including empty reports", () => {
  const state = host()
  expect(problems(state).map(item => [item.path, item.diagnostic.range.start.line])).toEqual([["a.rs", 1], ["a.rs", 9], ["z.rs", 2]])
  const pending = { ...state, overlays: { "a.rs": 2 } }
  expect(problems(pending).map(item => item.path)).toEqual(["z.rs"])
  expect(problems(putDiagnostics(pending, { ...report("a.rs", []), scope: "overlay", revision: 2 })).length).toBe(1)
  expect(problems({ ...state, phase: "disconnected" })).toEqual([])
})

test("text, path, scope and severity filters intersect without changing navigation order", () => {
  const items = problems(host())
  const open = new Set(["a.rs"])
  expect(filterProblems(items, { ...DEFAULT_FILTER, scope: "open", text: "MISSING", path: "A.RS", severities: ["warning"] }, "z.rs", open)).toEqual([items[1]])
  expect(filterProblems(items, { ...DEFAULT_FILTER, scope: "active" }, "z.rs", open)).toEqual([items[2]])
  expect(filterProblems(items, { ...DEFAULT_FILTER, scope: "active" }, null, open)).toEqual([])
  expect(filterProblems(items, { ...DEFAULT_FILTER, severities: [] }, null, open)).toEqual([])
})

test("F8 moves strictly past the cursor and wraps in both directions", () => {
  const items = problems(host())
  expect(nextProblem(items, "a.rs", { line: 1, character: 4 }, 1)).toBe(items[1])
  expect(nextProblem(items, "a.rs", { line: 1, character: 4 }, -1)).toBe(items[2])
  expect(nextProblem(items, "z.rs", { line: 2, character: 4 }, 1)).toBe(items[0])
  expect(nextProblem(items, "a.rs", { line: 9, character: 5 }, -1)).toBe(items[1])
  expect(nextProblem([], "a.rs", { line: 0, character: 0 }, 1)).toBeUndefined()
})

test("grouping sorts files without losing duplicate references", () => {
  expect(groupByPath([{ path: "z", n: 1 }, { path: "a", n: 2 }, { path: "z", n: 3 }])).toEqual([{ path: "a", items: [{ path: "a", n: 2 }] }, { path: "z", items: [{ path: "z", n: 1 }, { path: "z", n: 3 }] }])
})

test("disabled and disconnected states do not claim there are no problems", () => {
  expect(intelStatus(undefined, false)).toBe("Disabled")
  expect(intelStatus(emptyIntelHost(), true)).toBe("Disconnected")
  expect(intelStatus({ ...emptyIntelHost(), phase: "connecting" }, true)).toBe("Indexing")
})

test("unrelated revisions preserve aggregate, count and unchanged problem row identities", () => {
  const state = host()
  const items = problems(state)
  const counts = problemCounts(state)
  const revised = { ...state, overlays: { "other.rs": 2 }, drafts: { "other.rs": 2 } }
  expect(problems(revised)).toBe(items)
  expect(problemCounts(revised)).toBe(counts)
  const changed = putDiagnostics(revised, report("z.rs", [diagnostic(4)]))
  expect(problems(changed)[0]).toBe(items[0])
  expect(problems(changed)[1]).toBe(items[1])
  expect(problems(changed)[2]).not.toBe(items[2])
  expect(problems({ ...revised, overlays: { "a.rs": 2 } })).toEqual([items[2]])
})
