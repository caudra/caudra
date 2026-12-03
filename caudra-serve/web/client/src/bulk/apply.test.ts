import { expect, test } from "bun:test"

import {
  applyTo,
  ATTEMPTS,
  bulkPort,
  CHANGED_ON_NODE,
  DEFAULT_SWITCHING,
  FIRST_BACKOFF_MS,
  lockedOut,
  noAnswer,
  NOT_PLAIN_ON_NODE,
  notSetText,
  REMOVES_SETTING,
  retried,
  settingFit,
  settingOperation,
  strategyFit,
  strategyOperation,
  strategyPatch,
  WENT_OFFLINE,
  type BulkClients,
  type BulkOperation,
  type BulkPort,
  type NodeRead,
  type ReadyRead,
} from "@/bulk/apply"
import type { Accounts } from "@/accounts/api"
import { PROVIDER } from "@/accounts/fixture"
import { READ_ONLY_ACCOUNTS } from "@/accounts/pool"
import { receiptText } from "@/bulk/outcomes"
import { Refused } from "@/lib/api"
import { nodeIdSchema } from "@/lib/node"
import type { Envelope, SettingField, Stored } from "@/settings/api"

const GPU = nodeIdSchema.parse("g".repeat(43))
const ROW = { id: GPU, label: "gpu" }
const BUSY = new Refused("busy", 503, { error: "busy", kind: "accounts_busy" })
const OFFLINE = new Refused("This node is paired but not linked now", 503)
const NO_ANSWER = new TypeError("Failed to fetch")
const DRAINING = new Refused("The server is shutting down", 503, { error: "draining", kind: "shutting_down" })
const STALE = new Refused("stale", 412, { error: "stale", kind: "stale_revision" })
const PARTLY = new Refused("partly", 500, { error: "partly", kind: "partly_saved" })
const INVALID = new Refused("Enter a number no higher than 100.", 422, { error: "invalid", kind: "invalid" })
const SET_LIGHT: Extract<BulkOperation, { kind: "setting" }> = {
  kind: "setting", source: nodeIdSchema.parse("self"), key: "ui.theme", label: "Theme", edit: { op: "set", key: "ui.theme", value: "light" },
  previous: null,
}
const READ: ReadyRead = { state: "ready", revision: "7", fit: "change", view: { before: "Not set", after: "light", effective: null, applies: "now" }, patch: null }
const TEXT: SettingField = {
  key: "ui.greeting", name: "greeting", kind: "text", default: null, default_text: null, min: null, max: null, choices: [],
  env: null, env_overrides: false, description: "", secret: false, scope: "both", applies: "now",
}
const LIST: SettingField = { ...TEXT, key: "ui.paths", kind: "list" }
const holding = (value: string | string[]): Envelope => ({ stored: { state: "value", value }, effective: null, source: "global", locked_by: null, revision: "1", applies: "now", env_invalid: false })
const value = (shown: string) => ({ state: "value" as const, value: shown })
const instantly = async () => {}

function port(writes: (() => Promise<"now">)[], fresh: NodeRead = { ...READ, fit: "unchanged" }) {
  const reads: string[] = []
  const answer: BulkPort = {
    read: async (node) => { reads.push(node); return fresh },
    write: () => writes.shift()!(),
  }
  return { answer, reads }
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
  expect(settingOperation(SET_LIGHT.source, field, envelope, undefined)).toBeNull()
})

test("a plain value is copied", () => {
  expect(settingOperation(SET_LIGHT.source, TEXT, holding("hello"), undefined)).toMatchObject({ edit: { op: "set", key: TEXT.key, value: "hello" } })
})

test("a strategy sends only the fields that differ, and a node with its own thresholds keeps them", () => {
  const ordered = { ...DEFAULT_SWITCHING, strategy: "ordered" as const }
  const operation: Extract<BulkOperation, { kind: "strategy" }> = { kind: "strategy", source: GPU, provider: "anthropic", label: "Anthropic", values: ordered, previous: DEFAULT_SWITCHING }
  expect(strategyPatch(DEFAULT_SWITCHING, ordered)).toEqual({ strategy: "ordered" })
  expect(strategyFit(operation, DEFAULT_SWITCHING)).toBe("change")
  expect(strategyFit(operation, { ...DEFAULT_SWITCHING, switch_below: 10 })).toBe("different")
  expect(strategyFit(operation, ordered)).toBe("unchanged")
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
  const written = await applyTo(answer, ROW, READ)
  expect(written.result).toEqual({ node: GPU, label: "gpu", outcome: "changed", reason: CHANGED_ON_NODE })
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
  expect((await applyTo(answer, ROW, READ)).result).toEqual({ node: GPU, label: "gpu", outcome, reason })
})

test("a partly saved write is read again, and counts as saved once the node holds the value", async () => {
  const { answer, reads } = port([() => Promise.reject(PARTLY)])
  expect((await applyTo(answer, ROW, READ)).result.outcome).toBe("saved")
  expect(reads).toEqual([GPU])
})

test("a receipt cut off by a reload counts a write never sent apart from one sent without an answer", () => {
  const receipt = { title: "ui.theme", at: 0, nodes: [{ label: "gpu", outcome: "saved" as const }, { label: "lab", outcome: "sending" as const }, { label: "nas", outcome: "queued" as const }] }
  expect(receiptText(receipt)).toBe("ui.theme: 1 saved, 1 not sent, 1 outcome unknown.")
})

/** Clients of one node that answers `operations`, stores `envelope` for the theme, and lists `accounts`. */
function clients(operations: string[], envelope: Envelope, accounts: Accounts = { revision: "3", providers: [PROVIDER] }): BulkClients {
  const refuse = () => Promise.reject(new Error("not read here"))
  return {
    settings: { operations: async () => operations, schema: refuse, read: async () => ({ revision: "1", project: null, settings: { [SET_LIGHT.key]: envelope } }), write: refuse },
    accounts: { list: async () => accounts, refresh: refuse },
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
  expect(await bulkPort(SET_LIGHT, clients(SETTINGS_OPERATIONS, envelope), instantly).read(GPU)).toEqual({ state: "not_attempted", reason })
})

test("a reset says it removes the key, and names a default only where the node says it is in force", async () => {
  const reset: BulkOperation = { ...SET_LIGHT, edit: { op: "unset", key: SET_LIGHT.key }, previous: value("light") }
  const read = await bulkPort(reset, clients(SETTINGS_OPERATIONS, themed(value("light"))), instantly).read(GPU)
  expect(read.state === "ready" && read.view).toMatchObject({ before: "light", after: REMOVES_SETTING })
  const unset = await bulkPort(SET_LIGHT, clients(SETTINGS_OPERATIONS, themed(null)), instantly).read(GPU)
  expect(unset.state === "ready" && unset.view.before).toBe(notSetText("dark"))
  const overridden = await bulkPort(SET_LIGHT, clients(SETTINGS_OPERATIONS, { ...themed(null), source: "env", effective: value("solarized") }), instantly).read(GPU)
  expect(overridden.state === "ready" && overridden.view.before).toBe(notSetText(null))
})

test("a strategy goes only to a node that says it takes account changes", async () => {
  const strategy = strategyOperation(SET_LIGHT.source, PROVIDER)
  expect(await bulkPort(strategy, clients(["accounts.read"], themed(null)), instantly).read(GPU)).toEqual({ state: "not_attempted", reason: READ_ONLY_ACCOUNTS })
  expect((await bulkPort(strategy, clients(["accounts.read", "accounts.write"], themed(null)), instantly).read(GPU)).state).toBe("ready")
})
