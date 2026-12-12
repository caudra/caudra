import { expect, test } from "bun:test"

import {
  applyTo,
  ATTEMPTS,
  BATCH_REFUSED,
  bulkPort,
  CHANGED_ON_NODE,
  DEFAULT_SWITCHING,
  FIRST_BACKOFF_MS,
  lockedOut,
  noAnswer,
  NOT_PLAIN_ON_NODE,
  notSetText,
  operationNames,
  operationTitle,
  PARTLY_STOPPED,
  plannedResult,
  STOPPED_AFTER_FAILURE,
  STRATEGY_FIELDS,
  REMOVES_SETTING,
  retried,
  settingFit,
  settingItem,
  settingOperation,
  strategyFit,
  strategyOperation,
  strategyPatch,
  WENT_OFFLINE,
  type BulkClients,
  type BulkOperation,
  type BulkPort,
  type NodeRead,
  type ReadyItem,
  type ReadyRead,
  type SettingItem,
  type StrategyItem,
  type Written,
} from "@/bulk/apply"
import type { ProviderAccounts } from "@/provider-accounts/api"
import { PROVIDER } from "@/provider-accounts/fixture"
import { READ_ONLY_PROVIDER_ACCOUNTS } from "@/provider-accounts/pool"
import { NOT_SENT_DETAIL, receiptText, type ItemResult } from "@/bulk/outcomes"
import { Refused } from "@/lib/api"
import { nodeIdSchema } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { Envelope, SettingField, Stored } from "@/settings/api"

const GPU = testNodeId("gpu")
const ROW = { id: GPU, label: "gpu" }
const BUSY = new Refused("busy", 503, { error: "busy", kind: "provider_accounts_busy" })
const OFFLINE = new Refused("This node is paired but not linked now", 503)
const NO_ANSWER = new TypeError("Failed to fetch")
const DRAINING = new Refused("The server is shutting down", 503, { error: "draining", kind: "shutting_down" })
const STALE = new Refused("stale", 412, { error: "stale", kind: "stale_revision" })
const PARTLY = new Refused("partly", 500, { error: "partly", kind: "partly_saved" })
const WRITE_FAILED = new Refused("The node could not save the change", 500, { error: "write failed", kind: "write_failed" })
const INVALID = new Refused("Enter a number no higher than 100.", 422, { error: "invalid", kind: "invalid" })
const SOURCE = nodeIdSchema.parse("self")
const SET_LIGHT: SettingItem = { key: "ui.theme", label: "ui.theme", edit: { op: "set", key: "ui.theme", value: "light" }, previous: null }
const LIGHT: BulkOperation = { kind: "setting", source: SOURCE, items: [SET_LIGHT] }
const THEME_READ: ReadyItem = { key: SET_LIGHT.key, label: SET_LIGHT.label, state: "ready", fit: "change", view: { before: "Not set", after: "light", effective: null, applies: "now" }, patch: null }
const READ: ReadyRead = { state: "ready", revision: "7", items: [THEME_READ] }
const TEXT: SettingField = {
  key: "ui.greeting", name: "greeting", kind: "text", default: null, default_text: null, min: null, max: null, choices: [],
  env: null, env_overrides: false, description: "", secret: false, scope: "both", applies: "now",
}
const LIST: SettingField = { ...TEXT, key: "ui.paths", kind: "list" }
const holding = (value: string | string[]): Envelope => ({ stored: { state: "value", value }, effective: null, source: "global", locked_by: null, revision: "1", applies: "now", env_invalid: false })
const value = (shown: string) => ({ state: "value" as const, value: shown })
const instantly = async () => {}

function port(writes: (() => Promise<Written>)[], fresh: NodeRead = { ...READ, items: [{ ...THEME_READ, fit: "unchanged" }] }, batches: BulkPort["batches"] = (items) => [[...items]]) {
  const reads: string[] = []
  const sent: { revision: string; keys: string[] }[] = []
  const answer: BulkPort = {
    read: async (node) => { reads.push(node); return fresh },
    batches,
    write: (_, revision, items, signal) => { signal?.throwIfAborted(); sent.push({ revision, keys: items.map((item) => item.key) }); return writes.shift()!() },
  }
  return { answer, reads, sent }
}

test.each([
  ["a node that stores nothing, as the source did, takes it", null, "change"],
  ["a node that stores the default has a value of its own", value("dark"), "different"],
  ["a node that holds it already is unchanged", value("light"), "unchanged"],
  ["a node with its own value keeps it", value("solarized"), "different"],
  ["a reference is never matched", { state: "reference" as const, reference: "{env:THEME}" }, "different"],
] as const)("%s", (_, stored, fit) => {
  expect(settingFit(SET_LIGHT, stored)).toBe(fit)
})

test.each([
  ["a node that stores nothing takes it", null, "change"],
  ["a node that stores the default keeps it", value("dark"), "different"],
  ["a node that stores another value keeps it", value("solarized"), "different"],
] as const)("without the source's history, %s", (_, stored, fit) => {
  expect(settingFit({ ...SET_LIGHT, previous: undefined }, stored)).toBe(fit)
})

test("a reset leaves a node unset as it is and changes one still on the old value", () => {
  const reset = { ...SET_LIGHT, edit: { op: "unset" as const, key: "ui.theme" }, previous: value("light") }
  expect(settingFit(reset, null)).toBe("unchanged")
  expect(settingFit(reset, value("light"))).toBe("change")
  expect(settingFit(reset, value("solarized"))).toBe("different")
  expect(settingFit({ ...reset, previous: undefined }, value("light"))).toBe("different")
})

test.each([
  ["a whole reference", TEXT, holding("{env:GREETING}")],
  ["a reference inside a value", TEXT, holding("hello {file:~/name.txt}")],
  ["a reference in a list item", LIST, holding(["/srv", "{env:HOME}/work"])],
])("%s is never copied", (_, field, envelope) => {
  expect(settingOperation(SOURCE, field, envelope, undefined)).toBeNull()
})

test("a plain value is copied", () => {
  expect(settingOperation(SOURCE, TEXT, holding("hello"), undefined)).toMatchObject({ items: [{ edit: { op: "set", key: TEXT.key, value: "hello" } }] })
})

test("a strategy sends only the fields that differ, and a node with its own thresholds keeps them", () => {
  const ordered = { ...DEFAULT_SWITCHING, strategy: "ordered" as const }
  const item: StrategyItem = { key: "anthropic", label: "Anthropic", fields: STRATEGY_FIELDS, values: ordered, previous: DEFAULT_SWITCHING }
  expect(strategyPatch(DEFAULT_SWITCHING, ordered)).toEqual({ strategy: "ordered" })
  expect(strategyFit(item, DEFAULT_SWITCHING)).toBe("change")
  expect(strategyFit(item, { ...DEFAULT_SWITCHING, switch_below: 10 })).toBe("different")
  expect(strategyFit(item, ordered)).toBe("unchanged")
})

test("a strategy copying only some fields compares and sends those alone", () => {
  const wanted = { ...DEFAULT_SWITCHING, strategy: "ordered" as const, switch_below: 10 }
  const item: StrategyItem = { key: "anthropic", label: "Anthropic", fields: ["strategy"], values: wanted, previous: DEFAULT_SWITCHING }
  const ownThresholds = { ...DEFAULT_SWITCHING, prefer_below: 40 }
  expect(strategyFit(item, ownThresholds)).toBe("change")
  expect(strategyFit(item, { ...ownThresholds, strategy: "ordered" })).toBe("unchanged")
  expect(strategyPatch(ownThresholds, wanted, item.fields)).toEqual({ strategy: "ordered" })
})

test.each([
  ["a node gone offline", OFFLINE],
  ["any other unavailable answer", DRAINING],
])("%s is not asked again", async (_, error) => {
  let calls = 0
  await expect(retried(async () => { calls += 1; throw error }, instantly)).rejects.toBe(error)
  expect(calls).toBe(1)
})

test("a busy node is asked again with a doubling wait, at most the set number of times", async () => {
  const waits: number[] = []
  let calls = 0
  const busy = retried(async () => { calls += 1; throw BUSY }, async (ms) => { waits.push(ms) })
  await expect(busy).rejects.toBe(BUSY)
  expect(calls).toBe(ATTEMPTS)
  expect(waits).toEqual([FIRST_BACKOFF_MS, FIRST_BACKOFF_MS * 2, FIRST_BACKOFF_MS * 4])
  let answered = 0
  expect(await retried(async () => (answered++ === 0 ? Promise.reject(BUSY) : "now"), instantly)).toBe("now")
})

test("a write that meets a change reads the node again and saves nothing", async () => {
  const { answer, reads } = port([() => Promise.reject(STALE)], { ...READ, revision: "8" })
  const written = await applyTo(answer, ROW, READ, false)
  expect(written.result).toMatchObject({ node: GPU, label: "gpu", outcome: "changed", reason: CHANGED_ON_NODE })
  expect(written.fresh).toEqual({ ...READ, revision: "8" })
  expect(reads).toEqual([GPU])
})

test.each([
  ["a refusal names the node's reason", INVALID, "refused", INVALID.message],
  ["a node gone offline is offline", OFFLINE, "offline", WENT_OFFLINE],
  ["a node still busy failed with its reason", BUSY, "failed", BUSY.message],
  ["another unavailable answer failed with its reason", DRAINING, "failed", DRAINING.message],
  ["a write that got no answer has an unknown outcome", NO_ANSWER, "unknown", noAnswer(NO_ANSWER.message)],
] as const)("%s", async (_, error, outcome, reason) => {
  const { answer } = port([() => Promise.reject(error)])
  expect((await applyTo(answer, ROW, READ, false)).result).toEqual({ node: GPU, label: "gpu", outcome, reason, revision: READ.revision, items: [{ key: SET_LIGHT.key, label: SET_LIGHT.label, outcome, reason }] })
})

test("a partly saved last write is read again, and counts as saved once the node holds the value", async () => {
  const { answer, reads } = port([() => Promise.reject(PARTLY)], { ...READ, revision: "9", items: [{ ...THEME_READ, fit: "unchanged" }] })
  expect((await applyTo(answer, ROW, READ, false)).result).toMatchObject({ outcome: "saved", revision: "9" })
  expect(reads).toEqual([GPU])
})

test("a receipt cut off by a reload counts a write never sent apart from one sent without an answer", () => {
  const receipt = { title: "ui.theme", kind: "setting" as const, names: ["ui.theme"], at: 0, nodes: [{ label: "gpu", outcome: "saved" as const }, { label: "lab", outcome: "sending" as const }, { label: "nas", outcome: "queued" as const }] }
  expect(receiptText(receipt)).toBe("ui.theme: 1 saved, 1 not sent, 1 outcome unknown.")
})

/** Clients of one node that answers `operations`, stores `envelope` for the theme, and lists `providerAccounts`. */
function clients(operations: string[], envelope: Envelope, providerAccounts: ProviderAccounts = { revision: "3", providers: [PROVIDER] }): BulkClients {
  const refuse = () => Promise.reject(new Error("not read here"))
  return {
    settings: { operations: async () => operations, schema: refuse, read: async () => ({ revision: "1", project: null, settings: { [SET_LIGHT.key]: envelope } }), write: refuse },
    providerAccounts: { list: async () => providerAccounts, refresh: refuse },
    writer: {} as BulkClients["writer"],
  }
}
const SETTINGS_OPERATIONS = ["settings.read", "settings.write"]
const themed = (stored: Stored | null, locked_by: string | null = null): Envelope => ({
  stored, effective: stored ?? value("dark"), source: stored === null ? "default" : "global", locked_by, revision: "1", applies: "now", env_invalid: false,
})

test.each([
  ["a locked key", themed(value("dark"), "policy"), lockedOut("policy")],
  ["a reference", themed({ state: "reference", reference: "{env:THEME}" }), NOT_PLAIN_ON_NODE],
  ["a value naming a reference", themed(value("{env:THEME}")), NOT_PLAIN_ON_NODE],
  ["a value the page can't show", themed({ state: "hidden" }), NOT_PLAIN_ON_NODE],
] as const)("a node with %s is left alone, whatever the review chooses", async (_, envelope, reason) => {
  const read = await bulkPort(LIGHT, clients(SETTINGS_OPERATIONS, envelope), instantly).read(GPU)
  expect(read.state === "ready" && read.items).toEqual([{ key: SET_LIGHT.key, label: SET_LIGHT.label, state: "not_attempted", reason }])
  expect(plannedResult(ROW, read, true)).toMatchObject({ outcome: "not_attempted", reason })
})

test("a reset says it removes the key, and names a default only where the node says it is in force", async () => {
  const reset: BulkOperation = { ...LIGHT, items: [{ ...SET_LIGHT, edit: { op: "unset", key: SET_LIGHT.key }, previous: value("light") }] }
  const view = (read: NodeRead) => (read.state === "ready" && read.items[0]?.state === "ready" ? read.items[0].view : null)
  expect(view(await bulkPort(reset, clients(SETTINGS_OPERATIONS, themed(value("light"))), instantly).read(GPU))).toMatchObject({ before: "light", after: REMOVES_SETTING })
  expect(view(await bulkPort(LIGHT, clients(SETTINGS_OPERATIONS, themed(null)), instantly).read(GPU))?.before).toBe(notSetText("dark"))
  const overridden = await bulkPort(LIGHT, clients(SETTINGS_OPERATIONS, { ...themed(null), source: "env", effective: value("solarized") }), instantly).read(GPU)
  expect(view(overridden)?.before).toBe(notSetText(null))
})

test("a strategy goes only to a node that says it takes account changes", async () => {
  const strategy = strategyOperation(SOURCE, PROVIDER)
  expect(await bulkPort(strategy, clients(["provider_accounts.read"], themed(null)), instantly).read(GPU)).toEqual({ state: "not_attempted", reason: READ_ONLY_PROVIDER_ACCOUNTS })
  expect((await bulkPort(strategy, clients(["provider_accounts.read", "provider_accounts.write"], themed(null)), instantly).read(GPU)).state).toBe("ready")
})

const providerRead = (key: string): ReadyItem => ({ key, label: key, state: "ready", fit: "change", view: { before: "", after: "", effective: null, applies: null }, patch: { strategy: "ordered" } })
const saved = (revision: string) => async (): Promise<Written> => ({ revision, applies: ["now"] })
const eachAlone: BulkPort["batches"] = (items) => items.map((item) => [item])

test("each provider goes in its own write at the revision the last one answered, and a refusal stops the rest", async () => {
  const read: ReadyRead = { state: "ready", revision: "1", items: ["anthropic", "openai", "zai"].map(providerRead) }
  const { answer, sent } = port([saved("2"), () => Promise.reject(INVALID)], read, eachAlone)
  const { result } = await applyTo(answer, ROW, read, false)

  expect(sent).toEqual([{ revision: "1", keys: ["anthropic"] }, { revision: "2", keys: ["openai"] }])
  expect(result).toMatchObject({ outcome: "refused", reason: INVALID.message })
  expect(result.items.map((item) => [item.key, item.outcome, item.reason])).toEqual([
    ["anthropic", "saved", null],
    ["openai", "refused", INVALID.message],
    ["zai", "not_sent", STOPPED_AFTER_FAILURE],
  ])
})

test("several settings go in one write, and a node keeps the ones it holds a value of its own for", async () => {
  const read: ReadyRead = { state: "ready", revision: "4", items: [THEME_READ, { ...THEME_READ, key: "ui.font", label: "ui.font", fit: "different" }, { ...THEME_READ, key: "ui.size", label: "ui.size", fit: "unchanged" }] }
  const { answer, sent } = port([saved("5")], read)
  const { result } = await applyTo(answer, ROW, read, false)

  expect(sent).toEqual([{ revision: "4", keys: [SET_LIGHT.key] }])
  expect(result.outcome).toBe("saved")
  expect(result.items.map((item) => [item.key, item.outcome])).toEqual([[SET_LIGHT.key, "saved"], ["ui.font", "skipped"], ["ui.size", "unchanged"]])
})

const deferred = <T>() => {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((settle) => { resolve = settle })
  return { promise, resolve }
}
const PROVIDERS: ReadyRead = { state: "ready", revision: "1", items: ["anthropic", "openai", "zai"].map(providerRead) }
const outcomes = (items: readonly ItemResult[]) => items.map((item) => [item.key, item.outcome, item.reason])

test("closing while a provider's write is on its way sends none of the rest, and the one sent still saves", async () => {
  const first = deferred<Written>()
  const { answer, sent } = port([() => first.promise], PROVIDERS, eachAlone)
  const close = new AbortController()
  const applying = applyTo(answer, ROW, PROVIDERS, false, close.signal)

  close.abort()
  first.resolve({ revision: "2", applies: ["now"] })
  const { result } = await applying

  expect(sent).toEqual([{ revision: "1", keys: ["anthropic"] }])
  expect(result).toMatchObject({ outcome: "not_sent", reason: NOT_SENT_DETAIL, revision: "2" })
  expect(outcomes(result.items)).toEqual([["anthropic", "saved", null], ["openai", "not_sent", NOT_SENT_DETAIL], ["zai", "not_sent", NOT_SENT_DETAIL]])
})

test("closing while a busy node waits to be asked again asks it no more", async () => {
  const backoff = deferred<void>()
  const waiting = deferred<void>()
  let asked = 0
  const writer = { change: async () => { asked += 1; throw BUSY } } as unknown as BulkClients["writer"]
  const strategy: BulkOperation = { kind: "strategy", source: SOURCE, items: [] }
  const live = bulkPort(strategy, { ...clients([], themed(null)), writer }, () => { waiting.resolve(); return backoff.promise })
  const close = new AbortController()
  const applying = applyTo(live, ROW, { ...PROVIDERS, items: [providerRead("anthropic")] }, false, close.signal)
  await waiting.promise

  close.abort()
  backoff.resolve()
  const { result } = await applying

  expect(asked).toBe(1)
  expect(outcomes(result.items)).toEqual([["anthropic", "not_sent", NOT_SENT_DETAIL]])
})

test("a partly saved write stops the chain, so a provider changed meanwhile waits for a new review", async () => {
  const now: ReadyRead = { state: "ready", revision: "3", items: [{ ...providerRead("anthropic"), fit: "unchanged" }, { ...providerRead("openai"), fit: "different" }, providerRead("zai")] }
  const { answer, sent } = port([() => Promise.reject(PARTLY), saved("4")], now, eachAlone)
  const { result, fresh } = await applyTo(answer, ROW, PROVIDERS, true)

  expect(sent).toEqual([{ revision: "1", keys: ["anthropic"] }])
  expect(result).toMatchObject({ outcome: "changed", reason: PARTLY_STOPPED, revision: "1" })
  expect(outcomes(result.items)).toEqual([["anthropic", "saved", null], ["openai", "not_sent", PARTLY_STOPPED], ["zai", "not_sent", PARTLY_STOPPED]])
  expect(fresh).toEqual(now)
})

test("trying again sends only what did not save, against the revision the last saved write answered", async () => {
  const first = port([saved("2"), () => Promise.reject(WRITE_FAILED)], PROVIDERS, eachAlone)
  const { result } = await applyTo(first.answer, ROW, PROVIDERS, false)
  expect(result).toMatchObject({ outcome: "failed", revision: "2" })

  const again = port([saved("3"), saved("4")], PROVIDERS, eachAlone)
  const done = result.items.filter((item) => item.outcome === "saved")
  const retried = await applyTo(again.answer, ROW, { ...PROVIDERS, revision: result.revision! }, false, undefined, done)

  expect(again.sent).toEqual([{ revision: "2", keys: ["openai"] }, { revision: "3", keys: ["zai"] }])
  expect(retried.result).toMatchObject({ outcome: "saved", revision: "4" })
  expect(outcomes(retried.result.items)).toEqual([["anthropic", "saved", null], ["openai", "saved", null], ["zai", "saved", null]])
})

test("a refused write of several settings names each refused key's reason, and the rest were refused with it", async () => {
  const read: ReadyRead = { ...READ, items: [THEME_READ, { ...THEME_READ, key: "ui.size", label: "ui.size" }] }
  const problem = "Enter a number no higher than 100."
  const refusal = new Refused("Some values do not fit", 422, { error: "invalid", kind: "invalid", errors: [{ index: 1, key: null, kind: "too_high", message: problem }] })
  const { answer } = port([() => Promise.reject(refusal)], read)
  const { result } = await applyTo(answer, ROW, read, false)

  expect(result).toMatchObject({ outcome: "refused", reason: refusal.message })
  expect(outcomes(result.items)).toEqual([[SET_LIGHT.key, "refused", BATCH_REFUSED], ["ui.size", "refused", problem]])
})

test.each([
  ["keys that apply at different times each say when, and the node says nothing", ["now", "new_session"], undefined],
  ["keys that all apply at the same later time let the node say it", ["restart", "restart"], "restart"],
] as const)("%s", async (_, applies, node) => {
  const read: ReadyRead = { ...READ, items: [THEME_READ, { ...THEME_READ, key: "ui.size", label: "ui.size" }] }
  const { answer } = port([async () => ({ revision: "8", applies: [...applies] })], read)
  const { result } = await applyTo(answer, ROW, read, false)

  expect(result.applies).toBe(node)
  expect(result.items.map((item) => item.applies ?? "now")).toEqual([...applies])
})

test("a locked key is never copied", () => {
  expect(settingItem(TEXT, { ...holding("hello"), locked_by: "policy" }, undefined)).toBeNull()
})

test("a run's title shortens a long list, and its names keep every key", () => {
  const operation: BulkOperation = { ...LIGHT, items: ["a", "b", "c", "d", "e"].map((key) => ({ ...SET_LIGHT, key, label: key })) }
  expect(operationTitle(operation)).toBe("a, b and 3 more")
  expect(operationNames(operation)).toEqual(["a", "b", "c", "d", "e"])
})
