import { expect, test } from "bun:test"

import {
  applyTo,
  ATTEMPTS,
  CHANGED_ON_NODE,
  DEFAULT_SWITCHING,
  FIRST_BACKOFF_MS,
  retried,
  settingFit,
  strategyFit,
  strategyPatch,
  WENT_OFFLINE,
  type BulkOperation,
  type BulkPort,
  type NodeRead,
  type ReadyRead,
} from "@/bulk/apply"
import { receiptText } from "@/bulk/outcomes"
import { Refused } from "@/lib/api"
import { nodeIdSchema } from "@/lib/node"

const GPU = nodeIdSchema.parse("g".repeat(43))
const ROW = { id: GPU, label: "gpu" }
const BUSY = new Refused("busy", 503, { error: "busy", kind: "accounts_busy" })
const OFFLINE = new Refused("This node is paired but not linked now", 503)
const STALE = new Refused("stale", 412, { error: "stale", kind: "stale_revision" })
const PARTLY = new Refused("partly", 500, { error: "partly", kind: "partly_saved" })
const INVALID = new Refused("Enter a number no higher than 100.", 422, { error: "invalid", kind: "invalid" })
const SET_LIGHT: Extract<BulkOperation, { kind: "setting" }> = {
  kind: "setting", source: nodeIdSchema.parse("self"), key: "ui.theme", label: "Theme", edit: { op: "set", key: "ui.theme", value: "light" },
  previous: null, fallback: "dark", fallbackText: "dark",
}
const READ: ReadyRead = { state: "ready", revision: "7", fit: "change", view: { before: "Not set", after: "light", effective: null, lockedBy: null, applies: "now" }, patch: null }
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
  ["a node on the default takes it", null, "change"],
  ["a node that stores the default takes it", value("dark"), "change"],
  ["a node that holds it already is unchanged", value("light"), "unchanged"],
  ["a node with its own value keeps it", value("solarized"), "different"],
  ["a reference is never matched", { state: "reference" as const, reference: "{env:THEME}" }, "different"],
] as const)("%s", (_, stored, fit) => {
  expect(settingFit(SET_LIGHT, stored)).toBe(fit)
})

test("a reset leaves a node unset as it is and changes one still on the old value", () => {
  const reset = { ...SET_LIGHT, edit: { op: "unset" as const, key: "ui.theme" }, previous: value("light") }
  expect(settingFit(reset, null)).toBe("unchanged")
  expect(settingFit(reset, value("light"))).toBe("change")
  expect(settingFit(reset, value("solarized"))).toBe("different")
})

test("a strategy sends only the fields that differ, and a node with its own thresholds keeps them", () => {
  const ordered = { ...DEFAULT_SWITCHING, strategy: "ordered" as const }
  const operation: Extract<BulkOperation, { kind: "strategy" }> = { kind: "strategy", source: GPU, provider: "anthropic", label: "Anthropic", values: ordered, previous: DEFAULT_SWITCHING }
  expect(strategyPatch(DEFAULT_SWITCHING, ordered)).toEqual({ strategy: "ordered" })
  expect(strategyFit(operation, DEFAULT_SWITCHING)).toBe("change")
  expect(strategyFit(operation, { ...DEFAULT_SWITCHING, switch_below: 10 })).toBe("different")
  expect(strategyFit(operation, ordered)).toBe("unchanged")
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
  ["a node gone offline failed and can be retried", OFFLINE, "failed", WENT_OFFLINE],
  ["a node still busy failed with its reason", BUSY, "failed", BUSY.message],
] as const)("%s", async (_, error, outcome, reason) => {
  const { answer } = port([() => Promise.reject(error)])
  expect((await applyTo(answer, ROW, READ)).result).toEqual({ node: GPU, label: "gpu", outcome, reason })
})

test("a partly saved write is read again, and counts as saved once the node holds the value", async () => {
  const { answer, reads } = port([() => Promise.reject(PARTLY)])
  expect((await applyTo(answer, ROW, READ)).result.outcome).toBe("saved")
  expect(reads).toEqual([GPU])
})

test("a receipt names the nodes a reload cut off, and no value", () => {
  expect(receiptText({ title: "ui.theme", at: 0, nodes: [{ label: "gpu", outcome: "saved" }, { label: "lab", outcome: "pending" }] })).toBe("ui.theme: 1 saved, 1 unfinished (lab).")
})
