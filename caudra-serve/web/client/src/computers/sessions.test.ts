import { expect, test } from "bun:test"

import type { FundingView, ModelChoice, SessionItem, TurnEvent, TurnStatus, TurnView } from "@/computers/node-api"
import {
  accessDraft, accessOf, accessSummary, canRunCaudra, choiceKey, folderOf, joinTurn, LIMIT_INVALID, LIMIT_OVER_DAY, limitProblems, liveBlocks, nodeOutdated, readyBuild, suggestedLimits, transcriptBlocks, turnEndText,
  unseenTurn, withView, type LiveTurn,
} from "@/computers/sessions"

const PROMPT = "List the files"
const ANSWER = "There are two files."
const CHOICE: ModelChoice = { model: "local/small", account: "work", max_output: 8192, output_cap: 4096, maximum: { tokens: 100_000, cost_micros: 300_000 } }
const LARGE: ModelChoice = { ...CHOICE, model: "local/large", maximum: { tokens: 3_000_000, cost_micros: 9_000_000 } }
const FUNDING: FundingView = { review: { revision: 0 }, access: null, default_initiation: "guest", default_retention: "hub" }
const RUNNING: TurnStatus = { state: "running" }
const STARTED = 1_000

const item = (id: string, content: SessionItem["content"], change: Partial<SessionItem> = {}): SessionItem => ({ id, supersedes: null, subagent: null, partial: false, content, ...change })
const turn = (change: Partial<LiveTurn> = {}): LiveTurn => ({ session: "ses_a", started: STARTED, prompt: PROMPT, status: RUNNING, events: [], asks: [], next: 0, revision: 0, ...change })
const view = (change: Partial<TurnView>): TurnView => ({ turn: { host: "node_a", id: "pc_a", session: "ses_a" }, started_ms: STARTED, status: RUNNING, events: [], next: 0, revision: 1, asks: [], ...change })

test("suggested limits leave room for the largest request and stay within the day", () => {
  const small = suggestedLimits([CHOICE])
  expect(small.parent.maximum.cost_micros).toBe(2_000_000)
  expect(small.daily.maximum.cost_micros).toBe(10_000_000)
  const large = suggestedLimits([CHOICE, LARGE])
  expect(large.parent.maximum).toEqual({ cost_micros: 18_000_000, tokens: 6_000_000 })
  expect(large.daily.maximum).toEqual({ cost_micros: 90_000_000, tokens: 30_000_000 })
})

test("nothing is allowed until a model is chosen, and saved limits open as they were", () => {
  const draft = accessDraft(FUNDING, [CHOICE, LARGE])
  expect(accessOf(draft, [CHOICE, LARGE], null)).toBeNull()
  const access = accessOf({ ...draft, chosen: new Set([choiceKey(CHOICE)]) }, [CHOICE, LARGE], null)!
  expect(access.models).toEqual([{ model: CHOICE.model, account: CHOICE.account, output_cap: CHOICE.output_cap }])
  expect(accessSummary({ ...access, parent: { ...access.parent, maximum: { tokens: 1, cost_micros: 2_000_000 } } })).toStartWith("local/small · up to $2.00 a turn")
  const kept = { ...access, models: [{ model: CHOICE.model, account: CHOICE.account, output_cap: 7 }] }
  expect(accessOf(accessDraft({ ...FUNDING, access: kept }, [CHOICE]), [CHOICE], kept)).toEqual(kept)
})

test.each([
  ["0", "1000", LIMIT_INVALID],
  ["1.5", "1000", LIMIT_INVALID],
  ["", "1000", LIMIT_INVALID],
  ["1001", "1000", LIMIT_OVER_DAY],
  ["1000", "1000", undefined],
])("a turn's %p tokens of %p a day read as %p", (one, day, problem) => {
  const draft = accessDraft(FUNDING, [CHOICE])
  expect(limitProblems({ parent: { ...draft.parent, tokens: one }, daily: { ...draft.daily, tokens: day } }).parent.tokens).toBe(problem)
})

test.each([
  ["", "."],
  [" ./shop/ ", "shop"],
  ["shop/api", "shop/api"],
  ["../etc", null],
  ["/etc", null],
  ["a//b", null],
  ["a\\b", null],
])("folder %p is sent as %p", (text, folder) => {
  expect(folderOf(text)).toBe(folder)
})

test.each([
  ["independent", true],
  ["linked", true],
  ["disposable", false],
  ["draft", false],
] as const)("a %p computer can run Caudra: %p", (kind, can) => {
  expect(canRunCaudra({ lifecycle: { kind, template: null, pinned: null, system: null, boot: 1, revision: 1, pending: null, deadline_ms: null } })).toBe(can)
})

test("a build is ready only on a machine that speaks the hub's protocol, and one other than its newest is outdated", () => {
  const builds = { version: "1.0.0", protocol: 1, archives: [[1, 2], [3, 4]], url: "https://example.test/a", download: { state: "idle" as const } }
  expect(readyBuild(builds, null)).toEqual([1, 2])
  expect(readyBuild(builds, { ...builds, protocol: 2 })).toBeNull()
  expect(readyBuild({ ...builds, archives: [] }, null)).toBeNull()
  const status = { state: "registered" as const, enrollment: 1, hub: "node_a", repair: false }
  expect(nodeOutdated({ ...status, archive_sha256: [1, 2] }, builds)).toBe(false)
  expect(nodeOutdated({ ...status, archive_sha256: [3, 4] }, builds)).toBe(true)
  expect(nodeOutdated({ ...status, archive_sha256: [9, 9] }, builds)).toBe(true)
  expect(nodeOutdated({ ...status, archive_sha256: [9, 9] }, { ...builds, archives: [] })).toBe(false)
})

test("a turn grows by what each look adds, and another turn starts from nothing", () => {
  const first = withView(unseenTurn("ses_a", PROMPT), view({ events: [{ type: "text", text: "There " }], next: 1, revision: 2 }))
  const second = withView(first, view({ events: [{ type: "text", text: "are" }], next: 2, revision: 3 }))
  expect(liveBlocks(second.events)).toEqual([{ kind: "text", text: "There are" }])
  expect(second.prompt).toBe(PROMPT)
  const other = withView(second, view({ started_ms: STARTED + 1, events: [{ type: "text", text: "Yes." }], next: 1, revision: 1 }))
  expect(other).toEqual(turn({ started: STARTED + 1, prompt: null, events: [{ type: "text", text: "Yes." }], next: 1, revision: 1 }))
})

test("a tool shows once with how it stands, and asks show elsewhere", () => {
  const events: TurnEvent[] = [
    { type: "text", text: "Looking." },
    { type: "tool_started", id: "c1", name: "file_read" },
    { type: "asked", ask: { id: "a1", tool: "shell", scopes: [], input: "{}", cut: false } },
    { type: "settled", id: "a1" },
    { type: "tool_finished", id: "c1", name: "file_read", failed: true },
  ]
  expect(liveBlocks(events)).toEqual([{ kind: "text", text: "Looking." }, { kind: "tool", id: "c1", name: "file_read", state: "failed" }])
})

test("a transcript leaves out what was replaced and puts a result with its call", () => {
  const blocks = transcriptBlocks([
    item("1", { user: { text: PROMPT } }),
    item("2", { assistant: { text: "draft", summary: false } }),
    item("3", { assistant: { text: ANSWER, summary: false } }, { supersedes: "2" }),
    item("4", { tool_call: { call_id: "c1", name: "shell" } }),
    item("5", { tool_result: { call_id: "c1", text: "done", is_error: false } }, { partial: true }),
  ])
  expect(blocks.map((block) => block.kind)).toEqual(["user", "assistant", "tool"])
  expect(blocks.at(-1)).toEqual({ kind: "tool", id: "4", name: "shell", output: "done", failed: false, partial: true })
})

const asked = item("1", { user: { text: PROMPT } })
const answered = item("2", { assistant: { text: ANSWER, summary: false } })
const other = item("2", { assistant: { text: "Another answer.", summary: false } })
const streaming = turn({ events: [{ type: "text", text: `${ANSWER} And more.` }] })

test.each<[string, SessionItem[], LiveTurn | null, boolean, [number, string | null, number]]>([
  ["no turn", [asked, answered], null, false, [2, null, 0]],
  ["a turn the copy holds in part", [asked, answered], streaming, false, [1, null, 1]],
  ["a turn after another with the same prompt", [asked, other], streaming, false, [2, PROMPT, 1]],
  ["a turn the copy lacks", [], streaming, false, [0, PROMPT, 1]],
  ["a turn the copy holds whole", [asked, answered], streaming, true, [2, null, 0]],
])("%s shows once", (_, items, live, copied, [blocks, prompt, shown]) => {
  const joined = joinTurn(transcriptBlocks(items), live, copied)
  expect([joined.blocks.length, joined.prompt, joined.live.length]).toEqual([blocks, prompt, shown])
})

test.each<[TurnStatus, boolean]>([
  [RUNNING, false],
  [{ state: "ended", end: { type: "end_turn" }, failure: null }, false],
  [{ state: "ended", end: { type: "max_tokens" }, failure: null }, true],
  [{ state: "ended", end: { type: "failed", message: "Stopped" }, failure: { kind: "refused", reason: "denied" } }, true],
  [{ state: "refused", reason: "workspace" }, true],
  [{ state: "funding_changed" }, true],
  [{ state: "interrupted" }, true],
])("turn status %p says something: %p", (status, says) => {
  expect(turnEndText(status) !== null).toBe(says)
})

test("a refused request says the limits may be used up rather than the provider's words", () => {
  const ended = turnEndText({ state: "ended", end: { type: "failed", message: "raw" }, failure: { kind: "refused", reason: "denied" } })
  expect(ended!.text).toContain("limits")
  expect(turnEndText({ state: "ended", end: { type: "failed", message: "raw" }, failure: null })!.text).toBe("raw")
})
