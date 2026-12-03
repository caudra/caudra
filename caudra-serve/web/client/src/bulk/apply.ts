import type { AccountsWriter, PoolPatch, ProviderAccounts, Strategy } from "@/accounts/api"
import { MANAGEMENT_OFF, NODE_INCOMPATIBLE, NOT_MANAGED, type AccountsClient } from "@/accounts/fleet"
import { PREFER_LABEL, READ_ONLY_ACCOUNTS, STRATEGY_LABELS, SWITCH_LABEL } from "@/accounts/pool"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { WRITE_OPERATION, type Applies, type Envelope, type SettingEdit, type SettingField, type SettingsClient, type SettingValue, type Stored } from "@/settings/api"
import { fieldLabel, SOURCE_LABELS, storedText } from "@/settings/form"
import type { NodeResult, Outcome } from "@/bulk/outcomes"

const STALE_STATUS = 412
const UNAVAILABLE_STATUS = 503
const PARTLY_SAVED_KIND = "partly_saved"
const NOT_MANAGING_KIND = "not_managing"
/** How many times a node that answers 503 is asked in all, and how long the first wait before asking again is. */
export const ATTEMPTS = 4
export const FIRST_BACKOFF_MS = 500
/** What a node holds for a provider whose `[SLUG.switching]` table is missing, as `providers.toml` documents it. */
export const DEFAULT_SWITCHING: StrategyValues = { strategy: "drain", switch_below: 5, prefer_below: 20, windows: null }
/** The sources whose value in force is not the one in the global file. */
const OVERRIDING = new Set(["project", "env", "cli"])

export const OFFLINE_NOT_ATTEMPTED = "Offline. Caudra skips it and queues nothing for it."
export const SETTINGS_TOO_OLD = "This node's Caudra cannot change its settings from here. Update Caudra on the node."
export const KEY_UNKNOWN = "This node's Caudra does not know this setting."
export const NO_LONGER_MANAGED = "This server no longer manages this node."
export const DIFFERENT_KEPT = "It has a value of its own, so it keeps it. Choose Replace different values to change it too."
export const CHANGED_ON_NODE = "It changed on the node during the run, so Caudra saved nothing there. Review it again."
export const WENT_OFFLINE = "The node went offline before the change reached it, so it saved nothing."
export const NOT_SET = "Not set"
export const EVERY_WINDOW = "every window"
export const noProvider = (provider: string) => `This node has no ${provider} accounts.`
export const readFailed = (message: string) => `Could not read it: ${message}`
export const notSetText = (fallback: string | null) => (fallback === null ? NOT_SET : `${NOT_SET}, default ${fallback}`)
export const strategyText = (values: StrategyValues) =>
  `${STRATEGY_LABELS[values.strategy]}. ${PREFER_LABEL} ${values.prefer_below}%, ${SWITCH_LABEL.toLowerCase()} ${values.switch_below}%, watching ${values.windows === null ? EVERY_WINDOW : values.windows.join(", ")}.`

/** How Auto chooses among one provider's accounts, the part of it that means the same on every node. */
export interface StrategyValues {
  strategy: Strategy
  switch_below: number
  prefer_below: number
  /** Null for every window. */
  windows: string[] | null
}

/** One node-owned value copied from `source` to other nodes, and what `source` held before its last change on the
 * page, which tells a node still on the old value from one with a value of its own. */
export type BulkOperation =
  | { kind: "setting"; source: NodeId; key: string; label: string; edit: SettingEdit; previous: Stored | null; fallback: SettingValue | null; fallbackText: string | null }
  | { kind: "strategy"; source: NodeId; provider: string; label: string; values: StrategyValues; previous: StrategyValues }

/** What a node does with the operation: take it, have it already, or keep a value of its own. */
export type Fit = "change" | "unchanged" | "different"

/** What one node holds before and after, as the review shows it. */
export interface NodeView {
  before: string
  after: string
  /** The value in force where it is not the stored one, with where it comes from. */
  effective: string | null
  lockedBy: string | null
  applies: Applies | null
}

export type ReadyRead = { state: "ready"; revision: string; fit: Fit; view: NodeView; patch: PoolPatch | null }
/** One node as read before a write: ready, or left out with why. */
export type NodeRead = ReadyRead | { state: "not_attempted"; reason: string }

/** A node the flow may target, with why it would not be attempted, null when it would. */
export interface TargetRow {
  id: NodeId
  label: string
  online: boolean
  skip: string | null
}

/** The hub, then every paired node that is not revoked, by label, leaving out `source`. */
export function targetRows(hub: string, nodes: readonly LinkedNode[], source: NodeId | null): TargetRow[] {
  const paired = nodes
    .filter((node) => node.kind === "remote" && node.revoked_at === null)
    .map((node) => ({ id: node.id, label: node.label, online: node.online, skip: skipReason(node) }))
    .sort((left, right) => left.label.localeCompare(right.label) || left.id.localeCompare(right.id))
  return [{ id: SELF_NODE, label: hub, online: true, skip: null }, ...paired].filter((row) => row.id !== source)
}

function skipReason(node: LinkedNode): string | null {
  if (node.incompatible === true && !node.online) return NODE_INCOMPATIBLE
  if (!node.managed) return node.no_manage ? MANAGEMENT_OFF : NOT_MANAGED
  return node.online ? null : OFFLINE_NOT_ATTEMPTED
}

/** Copies what `source` stores for `field`: its value, or a reset when it stores none. */
export function settingOperation(source: NodeId, field: SettingField, envelope: Envelope, previous: Stored | null): BulkOperation {
  const edit: SettingEdit = envelope.stored?.state === "value" ? { op: "set", key: field.key, value: envelope.stored.value } : { op: "unset", key: field.key }
  return { kind: "setting", source, key: field.key, label: fieldLabel(field), edit, previous, fallback: field.default, fallbackText: field.default === null ? null : field.default_text }
}

export const strategyValues = (provider: ProviderAccounts): StrategyValues => ({
  strategy: provider.strategy ?? DEFAULT_SWITCHING.strategy,
  switch_below: provider.switch_below,
  prefer_below: provider.prefer_below,
  windows: provider.windows ?? null,
})

export function strategyOperation(source: NodeId, provider: ProviderAccounts, previous: StrategyValues = DEFAULT_SWITCHING): BulkOperation {
  return { kind: "strategy", source, provider: provider.provider, label: provider.name, values: strategyValues(provider), previous }
}

const sameValue = (left: unknown, right: unknown) => JSON.stringify(left) === JSON.stringify(right)

function sameStored(left: Stored | null, right: Stored | null): boolean {
  if (left === null || right === null) return left === right
  return left.state === "value" && right.state === "value" && sameValue(left.value, right.value)
}

/** How `stored` on a node meets `operation`: a key left unset counts as its default when matched against the old value. */
export function settingFit(operation: Extract<BulkOperation, { kind: "setting" }>, stored: Stored | null): Fit {
  const target: Stored | null = operation.edit.op === "set" ? { state: "value", value: operation.edit.value } : null
  if (sameStored(stored, target)) return "unchanged"
  const shown = (value: Stored | null): Stored | null => value ?? (operation.fallback === null ? null : { state: "value", value: operation.fallback })
  return sameStored(shown(stored), shown(operation.previous)) || sameStored(shown(stored), shown(target)) ? "change" : "different"
}

export function strategyFit(operation: Extract<BulkOperation, { kind: "strategy" }>, current: StrategyValues): Fit {
  if (sameValue(current, operation.values)) return "unchanged"
  return sameValue(current, operation.previous) ? "change" : "different"
}

/** The fields of `wanted` that differ from `current`. */
export function strategyPatch(current: StrategyValues, wanted: StrategyValues): PoolPatch {
  return Object.fromEntries(Object.entries(wanted).filter(([field, value]) => !sameValue(current[field as keyof StrategyValues], value))) as PoolPatch
}

/** What a node stores for a key, as the review shows it. */
export const valueText = (stored: Stored | null, fallback: string | null) => (stored === null ? notSetText(fallback) : storedText(stored))

/** Reads and writes one operation on any node. */
export interface BulkPort {
  read: (node: NodeId, signal?: AbortSignal) => Promise<NodeRead>
  write: (node: NodeId, read: ReadyRead) => Promise<Applies>
}

export interface BulkClients {
  settings: SettingsClient
  accounts: AccountsClient
  writer: AccountsWriter
}

function kindOf(error: Refused): unknown {
  const details = error.details
  return typeof details === "object" && details !== null && "kind" in details ? details.kind : undefined
}

/** Runs `work`, asking again with a doubling wait while the node answers 503, at most [`ATTEMPTS`] times. */
export async function retried<T>(work: () => Promise<T>, wait: (ms: number) => Promise<void>): Promise<T> {
  for (let attempt = 1; ; attempt += 1) {
    try {
      return await work()
    } catch (error) {
      if (!(error instanceof Refused) || error.status !== UNAVAILABLE_STATUS || attempt >= ATTEMPTS) throw error
      await wait(FIRST_BACKOFF_MS * 2 ** (attempt - 1))
    }
  }
}

/** Why a node could not be read, as a node left out of the write. */
function unread(error: unknown): NodeRead {
  if (error instanceof Refused && error.status === UNAVAILABLE_STATUS && kindOf(error) === undefined) return { state: "not_attempted", reason: OFFLINE_NOT_ATTEMPTED }
  if (error instanceof Refused && kindOf(error) === NOT_MANAGING_KIND) return { state: "not_attempted", reason: NO_LONGER_MANAGED }
  return { state: "not_attempted", reason: readFailed(errorMessage(error)) }
}

export function bulkPort(operation: BulkOperation, { settings, accounts, writer }: BulkClients, wait: (ms: number) => Promise<void>): BulkPort {
  async function readOnce(node: NodeId, signal?: AbortSignal): Promise<NodeRead> {
    if (operation.kind === "setting") {
      if (!(await settings.operations(node, signal)).includes(WRITE_OPERATION)) return { state: "not_attempted", reason: SETTINGS_TOO_OLD }
      const reply = await settings.read(node, undefined, signal)
      const envelope = reply.settings[operation.key]
      if (envelope === undefined) return { state: "not_attempted", reason: KEY_UNKNOWN }
      const effective = OVERRIDING.has(envelope.source) && envelope.effective !== null ? `${storedText(envelope.effective)} (${SOURCE_LABELS[envelope.source]})` : null
      const after = operation.edit.op === "set" ? storedText({ state: "value", value: operation.edit.value }) : notSetText(operation.fallbackText)
      return {
        state: "ready",
        revision: reply.revision,
        fit: settingFit(operation, envelope.stored),
        view: { before: valueText(envelope.stored, operation.fallbackText), after, effective, lockedBy: envelope.locked_by, applies: envelope.applies },
        patch: null,
      }
    }
    const listed = await accounts.list(node, signal)
    if (listed.revision === undefined) return { state: "not_attempted", reason: READ_ONLY_ACCOUNTS }
    const provider = listed.providers.find((shown) => shown.provider === operation.provider)
    if (provider === undefined) return { state: "not_attempted", reason: noProvider(operation.label) }
    const current = strategyValues(provider)
    return {
      state: "ready",
      revision: listed.revision,
      fit: strategyFit(operation, current),
      view: { before: strategyText(current), after: strategyText(operation.values), effective: null, lockedBy: null, applies: null },
      patch: strategyPatch(current, operation.values),
    }
  }
  return {
    read: (node, signal) => retried(() => readOnce(node, signal), wait).catch(unread),
    write: (node, read) =>
      retried(async () => {
        if (operation.kind === "setting") {
          const written = await settings.write(node, read.revision, [operation.edit])
          return written.changed.find((change) => change.key === operation.key)?.applies ?? read.view.applies ?? "now"
        }
        return (await writer.change(node, operation.provider, read.revision, read.patch ?? {})).applies
      }, wait),
  }
}

/** Writes `read` to `node` and answers its result, with what the node holds now when the write met a change. */
export async function applyTo(port: BulkPort, row: Pick<TargetRow, "id" | "label">, read: ReadyRead): Promise<{ result: NodeResult; fresh?: NodeRead }> {
  const result = (outcome: Outcome, reason: string | null, applies?: Applies): NodeResult => ({ node: row.id, label: row.label, outcome, reason, ...(applies && { applies }) })
  try {
    return { result: result("saved", null, await port.write(row.id, read)) }
  } catch (error) {
    if (!(error instanceof Refused)) return { result: result("failed", errorMessage(error)) }
    if (error.status === STALE_STATUS) return { result: result("changed", CHANGED_ON_NODE), fresh: await port.read(row.id) }
    if (kindOf(error) === PARTLY_SAVED_KIND) {
      const fresh = await port.read(row.id)
      const landed = fresh.state === "ready" && fresh.fit === "unchanged"
      return { result: landed ? result("saved", null) : result("failed", error.message), fresh }
    }
    if (error.status === UNAVAILABLE_STATUS) return { result: result("failed", kindOf(error) === undefined ? WENT_OFFLINE : error.message) }
    if (error.status >= 500) return { result: result("failed", error.message) }
    return { result: result("refused", error.message) }
  }
}

/** What the review leaves a node without a write: why not, or null when it is written. */
export function plannedResult(row: Pick<TargetRow, "id" | "label">, read: NodeRead, replace: boolean): NodeResult | null {
  const result = (outcome: Outcome, reason: string | null): NodeResult => ({ node: row.id, label: row.label, outcome, reason })
  if (read.state === "not_attempted") return result("not_attempted", read.reason)
  if (read.fit === "unchanged") return result("unchanged", null)
  if (read.fit === "different" && !replace) return result("skipped", DIFFERENT_KEPT)
  return null
}

export const operationTitle = (operation: BulkOperation) => (operation.kind === "setting" ? operation.key : `${operation.label} accounts`)
