import type { AccountsWriter, PoolPatch, ProviderAccounts, Strategy } from "@/accounts/api"
import { MANAGEMENT_OFF, NODE_INCOMPATIBLE, NOT_MANAGED, type AccountsClient } from "@/accounts/fleet"
import { PREFER_LABEL, READ_ONLY_ACCOUNTS, STRATEGY_LABELS, SWITCH_LABEL } from "@/accounts/pool"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { WRITE_OPERATION, type Applies, type Envelope, type SettingEdit, type SettingField, type SettingsClient, type Stored } from "@/settings/api"
import { copyable, fieldLabel, lockedBy, namesReference, SOURCE_LABELS, storedText } from "@/settings/form"
import type { NodeResult, Outcome } from "@/bulk/outcomes"

const NOT_FOUND_STATUS = 404
const STALE_STATUS = 412
const UNAVAILABLE_STATUS = 503
const PARTLY_SAVED_KIND = "partly_saved"
const NOT_MANAGING_KIND = "not_managing"
const BUSY_KIND = "accounts_busy"
const ACCOUNTS_WRITE_OPERATION = "accounts.write"
/** How many times a node whose accounts are busy is asked in all, and how long the first wait before asking again is. */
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
export const NOT_PLAIN_ON_NODE = "It holds a reference or a value this page can't show, so Caudra leaves it."
export const DIFFERENT_KEPT = "It has a value of its own, so it keeps it. Choose Replace different values to change it too."
export const CHANGED_ON_NODE = "It changed on the node during the run, so Caudra saved nothing there. Review it again."
export const WENT_OFFLINE = "The node went offline before the change reached it, so it saved nothing."
export const REMOVES_SETTING = "Removes the setting from this node's caudra.toml"
export const NOT_SET = "Not set"
export const EVERY_WINDOW = "every window"
export const lockedOut = (holder: string) => `${lockedBy(holder)}, so Caudra leaves it.`
export const noProvider = (provider: string) => `This node has no ${provider} accounts.`
export const readFailed = (message: string) => `Could not read it: ${message}`
export const noAnswer = (message: string) => `Caudra sent the change, but no answer came back (${message}). Check the node, or retry.`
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
 * page, which tells a node still on the old value from one with a value of its own. A setting's `previous` is null
 * when the key was not set, and undefined when the page never saw it change. */
export type BulkOperation =
  | { kind: "setting"; source: NodeId; key: string; label: string; edit: SettingEdit; previous: Stored | null | undefined }
  | { kind: "strategy"; source: NodeId; provider: string; label: string; values: StrategyValues; previous: StrategyValues }

/** What a node does with the operation: take it, have it already, or keep a value of its own. */
export type Fit = "change" | "unchanged" | "different"

/** What one node holds before and after, as the review shows it. */
export interface NodeView {
  before: string
  after: string
  /** The value in force where it is not the stored one, with where it comes from. */
  effective: string | null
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

/** Copies what `source` stores for `field`: its value, or a reset when it stores none. Null when the key may not be
 * copied: a secret, a value the page cannot show, or one naming a reference. */
export function settingOperation(source: NodeId, field: SettingField, envelope: Envelope, previous: Stored | null | undefined): BulkOperation | null {
  if (!copyable(field, envelope)) return null
  const edit: SettingEdit = envelope.stored?.state === "value" ? { op: "set", key: field.key, value: envelope.stored.value } : { op: "unset", key: field.key }
  return { kind: "setting", source, key: field.key, label: fieldLabel(field), edit, previous }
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

/** How what a node stores for a key meets `operation`, comparing what the files hold, never the defaults: a node
 * takes the change while it stores what the source stored before its last change. When the page never saw that
 * change, only a node that stores nothing for the key takes it. */
export function settingFit(operation: Extract<BulkOperation, { kind: "setting" }>, stored: Stored | null): Fit {
  const target: Stored | null = operation.edit.op === "set" ? { state: "value", value: operation.edit.value } : null
  if (sameStored(stored, target)) return "unchanged"
  if (operation.previous === undefined) return stored === null ? "change" : "different"
  return sameStored(stored, operation.previous) ? "change" : "different"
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

/** Whether the node answered that its accounts were busy, the one 503 worth asking again with the same revision. */
const busy = (error: unknown) => error instanceof Refused && error.status === UNAVAILABLE_STATUS && kindOf(error) === BUSY_KIND

/** Whether the hub answered that the node is not linked now, which it says with a 503 and no kind. */
const offline = (error: unknown) => error instanceof Refused && error.status === UNAVAILABLE_STATUS && kindOf(error) === undefined

/** Runs `work`, asking again with a doubling wait while the node's accounts are busy, at most [`ATTEMPTS`] times. */
export async function retried<T>(work: () => Promise<T>, wait: (ms: number) => Promise<void>): Promise<T> {
  for (let attempt = 1; ; attempt += 1) {
    try {
      return await work()
    } catch (error) {
      if (!busy(error) || attempt >= ATTEMPTS) throw error
      await wait(FIRST_BACKOFF_MS * 2 ** (attempt - 1))
    }
  }
}

/** Why a node could not be read, as a node left out of the write. */
function unread(error: unknown): NodeRead {
  if (offline(error)) return { state: "not_attempted", reason: OFFLINE_NOT_ATTEMPTED }
  if (error instanceof Refused && kindOf(error) === NOT_MANAGING_KIND) return { state: "not_attempted", reason: NO_LONGER_MANAGED }
  return { state: "not_attempted", reason: readFailed(errorMessage(error)) }
}

/** What a node stores for a key, its default only when the node says it is in force there. */
function storedOnNode(envelope: Envelope): string {
  if (envelope.stored !== null) return storedText(envelope.stored)
  return notSetText(envelope.source === "default" && envelope.effective !== null ? storedText(envelope.effective) : null)
}

/** Why a node keeps its key whatever the review chooses, null when the operation may write it. */
function keptReason(envelope: Envelope): string | null {
  if (envelope.locked_by !== null) return lockedOut(envelope.locked_by)
  if (envelope.stored !== null && (envelope.stored.state !== "value" || namesReference(envelope.stored))) return NOT_PLAIN_ON_NODE
  return null
}

export function bulkPort(operation: BulkOperation, { settings, accounts, writer }: BulkClients, wait: (ms: number) => Promise<void>): BulkPort {
  /** The operations `node` answers, none for a node too old to list them. */
  async function advertised(node: NodeId, signal?: AbortSignal): Promise<string[]> {
    try {
      return await settings.operations(node, signal)
    } catch (error) {
      if (error instanceof Refused && error.status === NOT_FOUND_STATUS) return []
      throw error
    }
  }
  async function readOnce(node: NodeId, signal?: AbortSignal): Promise<NodeRead> {
    if (operation.kind === "setting") {
      if (!(await advertised(node, signal)).includes(WRITE_OPERATION)) return { state: "not_attempted", reason: SETTINGS_TOO_OLD }
      const reply = await settings.read(node, undefined, signal)
      const envelope = reply.settings[operation.key]
      if (envelope === undefined) return { state: "not_attempted", reason: KEY_UNKNOWN }
      const kept = keptReason(envelope)
      if (kept !== null) return { state: "not_attempted", reason: kept }
      const effective = OVERRIDING.has(envelope.source) && envelope.effective !== null ? `${storedText(envelope.effective)} (${SOURCE_LABELS[envelope.source]})` : null
      const after = operation.edit.op === "set" ? storedText({ state: "value", value: operation.edit.value }) : REMOVES_SETTING
      return {
        state: "ready",
        revision: reply.revision,
        fit: settingFit(operation, envelope.stored),
        view: { before: storedOnNode(envelope), after, effective, applies: envelope.applies },
        patch: null,
      }
    }
    if (!(await advertised(node, signal)).includes(ACCOUNTS_WRITE_OPERATION)) return { state: "not_attempted", reason: READ_ONLY_ACCOUNTS }
    const listed = await accounts.list(node, signal)
    if (listed.revision === undefined) return { state: "not_attempted", reason: READ_ONLY_ACCOUNTS }
    const provider = listed.providers.find((shown) => shown.provider === operation.provider)
    if (provider === undefined) return { state: "not_attempted", reason: noProvider(operation.label) }
    const current = strategyValues(provider)
    return {
      state: "ready",
      revision: listed.revision,
      fit: strategyFit(operation, current),
      view: { before: strategyText(current), after: strategyText(operation.values), effective: null, applies: null },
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

/** Writes `read` to `node` and answers its result, with what the node holds now when the write met a change. A
 * write that failed keeps the revision the review read, so trying it again never writes over a change made since. */
export async function applyTo(port: BulkPort, row: Pick<TargetRow, "id" | "label">, read: ReadyRead): Promise<{ result: NodeResult; fresh?: NodeRead }> {
  const result = (outcome: Outcome, reason: string | null, applies?: Applies): NodeResult => ({ node: row.id, label: row.label, outcome, reason, ...(applies && { applies }) })
  try {
    return { result: result("saved", null, await port.write(row.id, read)) }
  } catch (error) {
    if (!(error instanceof Refused)) return { result: result("unknown", noAnswer(errorMessage(error))) }
    if (error.status === STALE_STATUS) return { result: result("changed", CHANGED_ON_NODE), fresh: await port.read(row.id) }
    if (kindOf(error) === PARTLY_SAVED_KIND) {
      const now = await port.read(row.id)
      return { result: now.state === "ready" && now.fit === "unchanged" ? result("saved", null) : result("failed", error.message) }
    }
    if (offline(error)) return { result: result("offline", WENT_OFFLINE) }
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
