import type { ProviderAccountsWriter, PoolPatch, ProviderAccountPool, Strategy } from "@/provider-accounts/api"
import { MANAGEMENT_OFF, NODE_INCOMPATIBLE, NOT_MANAGED, type ProviderAccountsClient } from "@/provider-accounts/fleet"
import { PREFER_LABEL, READ_ONLY_PROVIDER_ACCOUNTS, STRATEGY_LABELS, SWITCH_LABEL } from "@/provider-accounts/pool"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { WRITE_OPERATION, type Applies, type Envelope, type SettingEdit, type SettingField, type SettingsClient, type Stored } from "@/settings/api"
import { copyable, lockedBy, namesReference, refusedKeys, SOURCE_LABELS, storedText } from "@/settings/form"
import { NOT_SENT_DETAIL, type ItemResult, type NodeResult, type Outcome } from "@/bulk/outcomes"

const NOT_FOUND_STATUS = 404
const STALE_STATUS = 412
const UNAVAILABLE_STATUS = 503
const PARTLY_SAVED_KIND = "partly_saved"
const NOT_MANAGING_KIND = "not_managing"
const BUSY_KIND = "provider_accounts_busy"
const PROVIDER_ACCOUNTS_WRITE_OPERATION = "provider_accounts.write"
/** How many names a run's title lists before it counts the rest. */
const TITLE_NAMES = 3
/** How many times a node whose accounts are busy is asked in all, and how long the first wait before asking again is. */
export const ATTEMPTS = 4
export const FIRST_BACKOFF_MS = 500
/** What a node holds for a provider whose `[SLUG.switching]` table is missing, as `providers.toml` documents it. */
export const DEFAULT_SWITCHING: StrategyValues = { strategy: "drain", switch_below: 5, prefer_below: 20, windows: null }
/** The sources whose value in force is not the one in the global file. */
const OVERRIDING = new Set(["project", "env", "cli"])
/** Which outcome speaks for a node the review leaves without a write. */
const UNWRITTEN_ORDER: readonly Outcome[] = ["skipped", "not_attempted", "unchanged"]

export const OFFLINE_NOT_ATTEMPTED = "Offline. Caudra skips it and queues nothing for it."
export const SETTINGS_TOO_OLD = "This node's Caudra cannot change its settings from here. Update Caudra on the node."
export const KEY_UNKNOWN = "This node's Caudra does not know this setting."
export const NO_LONGER_MANAGED = "This server no longer manages this node."
export const NOT_PLAIN_ON_NODE = "It holds a reference or a value this page can't show, so Caudra leaves it."
export const DIFFERENT_KEPT = "It has a value of its own, so it keeps it. Choose Replace different values to change it too."
export const CHANGED_ON_NODE = "It changed on the node during the run, so Caudra did not save this change there. Review it again."
export const WENT_OFFLINE = "The node went offline before this change reached it, so it did not save it."
export const STOPPED_AFTER_FAILURE = "Caudra sent nothing more to this node after a change failed."
export const PARTLY_STOPPED = "A change saved only in part, so Caudra sent nothing more to this node. Review it again."
export const BATCH_REFUSED = "The node refused another setting in the same write, so it saved none of them."
export const REMOVES_SETTING = "Removes the setting from this node's caudra.toml"
export const NOT_SET = "Not set"
export const EVERY_WINDOW = "every window"
export const lockedOut = (holder: string) => `${lockedBy(holder)}, so Caudra leaves it.`
export const noProvider = (provider: string) => `This node has no ${provider} accounts.`
export const readFailed = (message: string) => `Could not read it: ${message}`
export const noAnswer = (message: string) => `Caudra sent the change, but no answer came back (${message}). Check the node, or retry.`
export const notSetText = (fallback: string | null) => (fallback === null ? NOT_SET : `${NOT_SET}, default ${fallback}`)

/** How Auto chooses among one provider's accounts, the part of it that means the same on every node. */
export interface StrategyValues {
  strategy: Strategy
  switch_below: number
  prefer_below: number
  /** Null for every window. */
  windows: string[] | null
}

/** The parts of a strategy that copy on their own. */
export type StrategyField = "strategy" | "thresholds" | "windows"
export const STRATEGY_FIELDS: readonly StrategyField[] = ["strategy", "thresholds", "windows"]
export const STRATEGY_FIELD_LABELS: Record<StrategyField, string> = { strategy: "Strategy", thresholds: "Switch thresholds", windows: "Quota windows" }
const FIELD_KEYS: Record<StrategyField, readonly (keyof StrategyValues)[]> = { strategy: ["strategy"], thresholds: ["prefer_below", "switch_below"], windows: ["windows"] }

const capitalized = (text: string) => text.charAt(0).toUpperCase() + text.slice(1)

export function strategyFieldText(values: StrategyValues, field: StrategyField): string {
  switch (field) {
    case "strategy":
      return STRATEGY_LABELS[values.strategy]
    case "thresholds":
      return `${PREFER_LABEL} ${values.prefer_below}%, ${SWITCH_LABEL.toLowerCase()} ${values.switch_below}%`
    case "windows":
      return capitalized(`watching ${values.windows === null ? EVERY_WINDOW : values.windows.join(", ")}`)
  }
}

export const strategyText = (values: StrategyValues, fields: readonly StrategyField[] = STRATEGY_FIELDS) =>
  `${fields.map((field) => strategyFieldText(values, field)).join(". ")}.`

/** One key copied from the source: its value, or a reset, and what the source held before its last change on the
 * page, which tells a node still on the old value from one with a value of its own. `previous` is null when the key
 * was not set, and undefined when the page never saw it change. */
export interface SettingItem {
  key: string
  label: string
  edit: SettingEdit
  previous: Stored | null | undefined
}

/** The chosen parts of how Auto chooses among one provider's accounts, keyed by the provider. */
export interface StrategyItem {
  key: string
  label: string
  fields: readonly StrategyField[]
  values: StrategyValues
  previous: StrategyValues
}

/** Node-owned values copied from `source` to other nodes: settings, or account strategies. */
export type BulkOperation =
  | { kind: "setting"; source: NodeId; items: SettingItem[] }
  | { kind: "strategy"; source: NodeId; items: StrategyItem[] }

/** What a node does with an item: take it, have it already, or keep a value of its own. */
export type Fit = "change" | "unchanged" | "different"

/** What one node holds before and after, as the review shows it. */
export interface NodeView {
  before: string
  after: string
  /** The value in force where it is not the stored one, with where it comes from. */
  effective: string | null
  applies: Applies | null
}

/** One item as read on a node: ready to compare, or left out with why. */
export type ItemRead = { key: string; label: string } & ({ state: "ready"; fit: Fit; view: NodeView; patch: PoolPatch | null } | { state: "not_attempted"; reason: string })
export type ReadyItem = Extract<ItemRead, { state: "ready" }>
export type ReadyRead = { state: "ready"; revision: string; items: ItemRead[] }
/** One node as read before a write: each item at one revision, or the node left out with why. */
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

/** Copies what the source stores for `field`: its value, or a reset when it stores none. Null when the key may not be
 * copied: a secret, a value the page cannot show, or one naming a reference. */
export function settingItem(field: SettingField, envelope: Envelope, previous: Stored | null | undefined): SettingItem | null {
  if (!copyable(field, envelope)) return null
  const edit: SettingEdit = envelope.stored?.state === "value" ? { op: "set", key: field.key, value: envelope.stored.value } : { op: "unset", key: field.key }
  return { key: field.key, label: field.key, edit, previous }
}

export function settingOperation(source: NodeId, field: SettingField, envelope: Envelope, previous: Stored | null | undefined): BulkOperation | null {
  const item = settingItem(field, envelope, previous)
  return item === null ? null : { kind: "setting", source, items: [item] }
}

export const strategyValues = (provider: ProviderAccountPool): StrategyValues => ({
  strategy: provider.strategy ?? DEFAULT_SWITCHING.strategy,
  switch_below: provider.switch_below,
  prefer_below: provider.prefer_below,
  windows: provider.windows ?? null,
})

export const strategyItem = (provider: ProviderAccountPool, fields: readonly StrategyField[] = STRATEGY_FIELDS, previous: StrategyValues = DEFAULT_SWITCHING): StrategyItem => ({
  key: provider.provider, label: provider.name, fields, values: strategyValues(provider), previous,
})

export function strategyOperation(source: NodeId, provider: ProviderAccountPool, previous: StrategyValues = DEFAULT_SWITCHING): BulkOperation {
  return { kind: "strategy", source, items: [strategyItem(provider, STRATEGY_FIELDS, previous)] }
}

const sameValue = (left: unknown, right: unknown) => JSON.stringify(left) === JSON.stringify(right)

function sameStored(left: Stored | null, right: Stored | null): boolean {
  if (left === null || right === null) return left === right
  return left.state === "value" && right.state === "value" && sameValue(left.value, right.value)
}

/** How what a node stores for a key meets `item`, comparing what the files hold, never the defaults: a node takes the
 * change while it stores what the source stored before its last change. When the page never saw that change, only a
 * node that stores nothing for the key takes it. */
export function settingFit(item: SettingItem, stored: Stored | null): Fit {
  const target: Stored | null = item.edit.op === "set" ? { state: "value", value: item.edit.value } : null
  if (sameStored(stored, target)) return "unchanged"
  if (item.previous === undefined) return stored === null ? "change" : "different"
  return sameStored(stored, item.previous) ? "change" : "different"
}

/** The values of `fields` alone, in a fixed order. */
const chosen = (values: StrategyValues, fields: readonly StrategyField[]) => fields.flatMap((field) => FIELD_KEYS[field].map((key) => values[key]))

export function strategyFit(item: StrategyItem, current: StrategyValues): Fit {
  const now = chosen(current, item.fields)
  if (sameValue(now, chosen(item.values, item.fields))) return "unchanged"
  return sameValue(now, chosen(item.previous, item.fields)) ? "change" : "different"
}

/** The values of `fields` in `wanted` that differ from `current`. */
export function strategyPatch(current: StrategyValues, wanted: StrategyValues, fields: readonly StrategyField[] = STRATEGY_FIELDS): PoolPatch {
  const keys = fields.flatMap((field) => FIELD_KEYS[field]).filter((key) => !sameValue(current[key], wanted[key]))
  return Object.fromEntries(keys.map((key) => [key, wanted[key]])) as PoolPatch
}

/** What a node stores for a key, as the review shows it. */
export const valueText = (stored: Stored | null, fallback: string | null) => (stored === null ? notSetText(fallback) : storedText(stored))

/** A node's new revision after a write, and when each item it wrote applies, in the order sent. */
export interface Written {
  revision: string
  applies: Applies[]
}

/** Reads and writes one operation on any node. */
export interface BulkPort {
  read: (node: NodeId, signal?: AbortSignal) => Promise<NodeRead>
  /** The requests a node's writes go in, in order: every setting in one, each provider in its own. */
  batches: (items: readonly ReadyItem[]) => ReadyItem[][]
  /** Sends nothing once `signal` aborts, and never cuts off a request already sent. */
  write: (node: NodeId, revision: string, items: readonly ReadyItem[], signal?: AbortSignal) => Promise<Written>
}

export interface BulkClients {
  settings: SettingsClient
  providerAccounts: ProviderAccountsClient
  writer: ProviderAccountsWriter
}

function kindOf(error: Refused): unknown {
  const details = error.details
  return typeof details === "object" && details !== null && "kind" in details ? details.kind : undefined
}

/** Whether the node answered that its accounts were busy, the one 503 worth asking again with the same revision. */
const busy = (error: unknown) => error instanceof Refused && error.status === UNAVAILABLE_STATUS && kindOf(error) === BUSY_KIND

/** Whether the hub answered that the node is not linked now, which it says with a 503 and no kind. */
const offline = (error: unknown) => error instanceof Refused && error.status === UNAVAILABLE_STATUS && kindOf(error) === undefined

/** Runs `work`, asking again with a doubling wait while the node's accounts are busy, at most [`ATTEMPTS`] times,
 * and never again once `signal` aborts, when it throws the signal's reason. */
export async function retried<T>(work: () => Promise<T>, wait: (ms: number) => Promise<void>, signal?: AbortSignal): Promise<T> {
  for (let attempt = 1; ; attempt += 1) {
    signal?.throwIfAborted()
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

function settingRead(item: SettingItem, envelope: Envelope | undefined): ItemRead {
  const named = { key: item.key, label: item.label }
  if (envelope === undefined) return { ...named, state: "not_attempted", reason: KEY_UNKNOWN }
  const kept = keptReason(envelope)
  if (kept !== null) return { ...named, state: "not_attempted", reason: kept }
  const effective = OVERRIDING.has(envelope.source) && envelope.effective !== null ? `${storedText(envelope.effective)} (${SOURCE_LABELS[envelope.source]})` : null
  const after = item.edit.op === "set" ? storedText({ state: "value", value: item.edit.value }) : REMOVES_SETTING
  return { ...named, state: "ready", fit: settingFit(item, envelope.stored), view: { before: storedOnNode(envelope), after, effective, applies: envelope.applies }, patch: null }
}

function strategyRead(item: StrategyItem, provider: ProviderAccountPool | undefined): ItemRead {
  const named = { key: item.key, label: item.label }
  if (provider === undefined) return { ...named, state: "not_attempted", reason: noProvider(item.label) }
  const current = strategyValues(provider)
  return {
    ...named,
    state: "ready",
    fit: strategyFit(item, current),
    view: { before: strategyText(current, item.fields), after: strategyText(item.values, item.fields), effective: null, applies: null },
    patch: strategyPatch(current, item.values, item.fields),
  }
}

export function bulkPort(operation: BulkOperation, { settings, providerAccounts, writer }: BulkClients, wait: (ms: number) => Promise<void>): BulkPort {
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
      return { state: "ready", revision: reply.revision, items: operation.items.map((item) => settingRead(item, reply.settings[item.key])) }
    }
    if (!(await advertised(node, signal)).includes(PROVIDER_ACCOUNTS_WRITE_OPERATION)) return { state: "not_attempted", reason: READ_ONLY_PROVIDER_ACCOUNTS }
    const listed = await providerAccounts.list(node, signal)
    if (listed.revision === undefined) return { state: "not_attempted", reason: READ_ONLY_PROVIDER_ACCOUNTS }
    return { state: "ready", revision: listed.revision, items: operation.items.map((item) => strategyRead(item, listed.providers.find((shown) => shown.provider === item.key))) }
  }
  async function writeOnce(node: NodeId, revision: string, items: readonly ReadyItem[]): Promise<Written> {
    if (operation.kind === "setting") {
      const edits = items.flatMap((item) => operation.items.find((listed) => listed.key === item.key)?.edit ?? [])
      const written = await settings.write(node, revision, edits)
      return { revision: written.revision, applies: items.map((item) => written.changed.find((change) => change.key === item.key)?.applies ?? item.view.applies ?? "now") }
    }
    const [item] = items
    if (item === undefined) return { revision, applies: [] }
    const changed = await writer.change(node, item.key, revision, item.patch ?? {})
    return { revision: changed.revision, applies: [changed.applies] }
  }
  return {
    read: (node, signal) => retried(() => readOnce(node, signal), wait, signal).catch(unread),
    batches: (items) => (operation.kind === "setting" ? [[...items]] : items.map((item) => [item])),
    write: (node, revision, items, signal) => retried(() => writeOnce(node, revision, items), wait, signal),
  }
}

const itemResult = (item: Pick<ItemRead, "key" | "label">, outcome: Outcome, reason: string | null, applies?: Applies): ItemResult =>
  ({ key: item.key, label: item.label, outcome, reason, ...(applies && { applies }) })

/** `read` without the items a write of this dialog saved on the node already. */
export function pending(read: ReadyRead, saved: readonly ItemResult[]): ReadyRead {
  if (saved.length === 0) return read
  const keys = new Set(saved.map((item) => item.key))
  return { ...read, items: read.items.filter((item) => !keys.has(item.key)) }
}

/** `items` in the order `read` lists them. */
function inOrder(read: ReadyRead, items: ItemResult[]): ItemResult[] {
  const order = new Map(read.items.map((item, index) => [item.key, index]))
  return items.sort((one, other) => (order.get(one.key) ?? 0) - (order.get(other.key) ?? 0))
}

/** What the review leaves each item of a node: a write, or an outcome without one. */
export function planItems(read: ReadyRead, replace: boolean): { writes: ReadyItem[]; left: ItemResult[] } {
  const writes: ReadyItem[] = []
  const left: ItemResult[] = []
  for (const item of read.items) {
    if (item.state === "not_attempted") left.push(itemResult(item, "not_attempted", item.reason))
    else if (item.fit === "unchanged") left.push(itemResult(item, "unchanged", null))
    else if (item.fit === "different" && !replace) left.push(itemResult(item, "skipped", DIFFERENT_KEPT))
    else writes.push(item)
  }
  return { writes, left }
}

/** What the review leaves a node without a write: why not, or null when it is written. `saved` are the items a write
 * of this dialog saved there already, which keep that outcome. */
export function plannedResult(row: Pick<TargetRow, "id" | "label">, read: NodeRead, replace: boolean, saved: readonly ItemResult[] = []): NodeResult | null {
  if (read.state === "not_attempted") return { node: row.id, label: row.label, outcome: "not_attempted", reason: read.reason, items: [...saved] }
  const { writes, left } = planItems(pending(read, saved), replace)
  if (writes.length > 0) return null
  const lead = UNWRITTEN_ORDER.flatMap((outcome) => left.find((item) => item.outcome === outcome) ?? [])[0]
  const outcome = lead?.outcome ?? (saved.length > 0 ? "saved" : "unchanged")
  return { node: row.id, label: row.label, outcome, reason: lead?.reason ?? null, items: inOrder(read, [...saved, ...left]) }
}

/** What a request that did not save came to: the node's outcome and why, each item it carried, why the requests after
 * it go unsent, and the node as it reads now when that tells more. */
interface Failure {
  outcome: Outcome
  reason: string
  items: ItemResult[]
  rest: string
  fresh?: NodeRead
}

const unsent = (batch: readonly ReadyItem[]): Failure =>
  ({ outcome: "not_sent", reason: NOT_SENT_DETAIL, items: batch.map((item) => itemResult(item, "not_sent", NOT_SENT_DETAIL)), rest: NOT_SENT_DETAIL })

async function failedWrite(port: BulkPort, row: Pick<TargetRow, "id">, batch: readonly ReadyItem[], error: unknown): Promise<Failure> {
  const all = (outcome: Outcome, reason: string, fresh?: NodeRead): Failure =>
    ({ outcome, reason, items: batch.map((item) => itemResult(item, outcome, reason)), rest: STOPPED_AFTER_FAILURE, ...(fresh && { fresh }) })
  if (!(error instanceof Refused)) return all("unknown", noAnswer(errorMessage(error)))
  if (error.status === STALE_STATUS) return all("changed", CHANGED_ON_NODE, await port.read(row.id))
  if (kindOf(error) === PARTLY_SAVED_KIND) return partlySaved(port, row, batch, error)
  if (offline(error)) return all("offline", WENT_OFFLINE)
  if (error.status >= 500) return all("failed", error.message)
  const problems = refusedKeys(error, batch.map((item) => item.key))
  if (Object.keys(problems).length === 0) return all("refused", error.message)
  return { outcome: "refused", reason: error.message, items: batch.map((item) => itemResult(item, "refused", problems[item.key] ?? BATCH_REFUSED)), rest: STOPPED_AFTER_FAILURE }
}

/** A request that saved part of its change: the node read again tells which items landed. Whatever it holds now
 * besides is unreviewed, so nothing more goes to it before a new review. */
async function partlySaved(port: BulkPort, row: Pick<TargetRow, "id">, batch: readonly ReadyItem[], error: Refused): Promise<Failure> {
  const now = await port.read(row.id)
  const landed = new Set(now.state === "ready" ? now.items.flatMap((held) => (held.state === "ready" && held.fit === "unchanged" ? [held.key] : [])) : [])
  const items = batch.map((item) => (landed.has(item.key) ? itemResult(item, "saved", null) : itemResult(item, "failed", error.message)))
  const whole = items.every((item) => item.outcome === "saved")
  return { outcome: whole ? "changed" : "failed", reason: whole ? PARTLY_STOPPED : error.message, items, rest: PARTLY_STOPPED, fresh: now }
}

/** Writes what the review leaves `read` to write on `node`, each request at the revision the last one answered,
 * stopping at the first that does not save, and answers its result, with what the node holds now when a write met a
 * change. `saved` are the items a write of this dialog saved there already: they are not sent again and keep that
 * outcome. Once `signal` aborts, nothing more is sent. The result's revision is the one the node's next request goes
 * against: the last a saved write answered, else `read`'s, so trying again never writes over a change made since. */
export async function applyTo(
  port: BulkPort,
  row: Pick<TargetRow, "id" | "label">,
  read: ReadyRead,
  replace: boolean,
  signal?: AbortSignal,
  saved: readonly ItemResult[] = [],
): Promise<{ result: NodeResult; fresh?: NodeRead }> {
  const { writes, left } = planItems(pending(read, saved), replace)
  const done: ItemResult[] = [...saved]
  let revision = read.revision
  let stop: Failure | null = null
  let fresh: NodeRead | undefined
  const batches = port.batches(writes)
  for (const [index, batch] of batches.entries()) {
    if (stop === null && signal?.aborted) stop = unsent([])
    if (stop !== null) {
      const reason = stop.rest
      done.push(...batch.map((item) => itemResult(item, "not_sent", reason)))
      continue
    }
    try {
      const written = await port.write(row.id, revision, batch, signal)
      revision = written.revision
      done.push(...batch.map((item, at) => itemResult(item, "saved", null, written.applies[at])))
    } catch (error) {
      const failed = signal?.aborted && error === signal.reason ? unsent(batch) : await failedWrite(port, row, batch, error)
      done.push(...failed.items)
      fresh = failed.fresh
      const last = index === batches.length - 1
      if (!last || failed.items.some((item) => item.outcome !== "saved")) stop = failed
      else if (fresh?.state === "ready") revision = fresh.revision
    }
  }
  const timings = new Set(done.flatMap((item) => (item.outcome === "saved" ? [item.applies ?? "now"] : [])))
  const [applies] = timings.size === 1 ? timings : []
  const result: NodeResult = {
    node: row.id,
    label: row.label,
    outcome: stop?.outcome ?? "saved",
    reason: stop?.reason ?? null,
    ...(applies !== undefined && applies !== "now" && { applies }),
    revision,
    items: inOrder(read, [...done, ...left]),
  }
  return fresh === undefined ? { result } : { result, fresh }
}

/** The keys or providers a run copies, never a value. */
export const operationNames = (operation: BulkOperation) => operation.items.map((item) => (operation.kind === "setting" ? item.key : item.label))

/** What a run is called where it is remembered: the first few of its names, counting the rest. */
export function operationTitle(operation: BulkOperation): string {
  const names = operationNames(operation)
  const shown = names.length <= TITLE_NAMES ? names.join(", ") : `${names.slice(0, TITLE_NAMES - 1).join(", ")} and ${names.length - TITLE_NAMES + 1} more`
  return operation.kind === "setting" ? shown : `${shown} accounts`
}
