import { useEffect, useRef, useState } from "react"

import type { ProviderAccounts } from "@/provider-accounts/api"
import { eachAtMost, NODES_AT_ONCE } from "@/provider-accounts/fleet"
import { applyTo, bulkPort, operationNames, operationTitle, pending, plannedResult, SETTINGS_TOO_OLD, targetRows, type BulkOperation, type BulkPort, type NodeRead, type ReadyRead, type TargetRow } from "@/bulk/apply"
import { NOT_SENT_DETAIL, type ItemResult, type NodeResult, type Outcome, type Receipt, type Unanswered } from "@/bulk/outcomes"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import { READ_OPERATION, type SettingsReply, type SettingsSchema } from "@/settings/api"
import { hubName, listedNodes, useApp } from "@/store"

/** Where the flow stands: choosing what to copy, choosing nodes, checking each node, or reading what each did. */
export type BulkStep = "what" | "targets" | "review" | "results"

const wait = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms))

const RETRIED: ReadonlySet<Outcome> = new Set(["failed", "unknown"])
const NONE_SAVED: ReadonlyMap<NodeId, ItemResult[]> = new Map()

/** Each of `results`' nodes with the items its writes saved. */
const savedItems = (results: readonly NodeResult[]) => new Map(results.map((result) => [result.node, result.items.filter((item) => item.outcome === "saved")]))

/** The newest run of this page, the only one whose receipt the page keeps. */
let newestRun = 0

/** How far a read or a write over many nodes got. */
export interface Progress {
  done: number
  total: number
}

/**
 * Copies node-owned values to many nodes while `open`, once: each chosen node is read first, the review shows what
 * each holds and what it would hold, and the writes go to each node that takes any against the revision read there, at
 * most [`NODES_AT_ONCE`] at a time. A node offline or not managed is never attempted, and nothing waits for it. A node
 * that changed in between is read again and shown, never written over. Closing stops the run: a write already sent
 * still gets its answer, and the rest are never sent, on that node too. A node that saved some items keeps them: a
 * retry or a new review covers only the rest. `initial` is the operation, or null to choose one first, and
 * `preset` the nodes chosen at the start. `onReceipt` hears how the newest run of the page stands as each write goes
 * out and as each node answers.
 */
export function useBulkApply(initial: BulkOperation | null, open: boolean, preset: readonly NodeId[] = [], onReceipt?: (receipt: Receipt) => void, pause = wait) {
  const settings = useApp((state) => state.settingsClient)
  const providerAccounts = useApp((state) => state.providerAccountsClient)
  const writer = useApp((state) => state.providerAccountsWriter)
  const hub = useApp(hubName)
  const listed = useApp(listedNodes)
  const [operation, setOperation] = useState<BulkOperation | null>(initial)
  const [step, setStep] = useState<BulkStep>(initial === null ? "what" : "targets")
  const [chosen, setChosen] = useState<ReadonlySet<NodeId>>(new Set(preset))
  const [query, setQuery] = useState("")
  const [read, setReads] = useState<ReadonlyMap<NodeId, NodeRead>>(new Map())
  /** The items each node under a new review saved in an earlier run of the dialog. */
  const [saved, setSaved] = useState(NONE_SAVED)
  const [replace, setReplace] = useState(false)
  const [results, setResults] = useState<NodeResult[]>([])
  const [carried, setCarried] = useState<NodeResult[]>([])
  const [progress, setProgress] = useState<Progress | null>(null)
  const [running, setRunning] = useState(false)
  const cancel = useRef<AbortController | null>(null)
  /** The run whose results the dialog shows, 0 for none. */
  const showing = useRef(0)

  useEffect(() => {
    if (!open) return
    setOperation(initial)
    setStep(initial === null ? "what" : "targets")
    setChosen(new Set(preset))
    setQuery("")
    setReads(new Map())
    setSaved(NONE_SAVED)
    setReplace(false)
    setResults([])
    setCarried([])
    setProgress(null)
    setRunning(false)
    return () => {
      showing.current = 0
      cancel.current?.abort()
    }
  }, [open])

  const rows = targetRows(hub, listed, operation?.source ?? null)
  const port: BulkPort | null = operation === null ? null : bulkPort(operation, { settings, providerAccounts, writer }, pause)
  const targets = rows.filter((row) => chosen.has(row.id))
  /** What the review shows of each node: the items no earlier run saved there. */
  const reads = new Map([...read].map(([node, answer]) => [node, answer.state === "ready" ? pending(answer, saved.get(node) ?? []) : answer]))

  const choose = (row: TargetRow, on: boolean) => {
    const next = new Set(chosen)
    if (on) next.add(row.id)
    else next.delete(row.id)
    setChosen(next)
  }

  /** Chooses every row in `shown`, or none of them once all are chosen. */
  const chooseAll = (shown: readonly TargetRow[]) => {
    const on = !shown.every((row) => chosen.has(row.id))
    const next = new Set(chosen)
    for (const row of shown) {
      if (on) next.add(row.id)
      else next.delete(row.id)
    }
    setChosen(next)
  }

  const pick = (picked: BulkOperation) => {
    setOperation(picked)
    setStep("targets")
  }

  /** Reads `nodes`, each once, at most [`NODES_AT_ONCE`] at a time, leaving out the ones the list already rules out. */
  const readAll = async (nodes: readonly TargetRow[]) => {
    if (port === null) return new Map<NodeId, NodeRead>()
    cancel.current?.abort()
    const signal = (cancel.current = new AbortController()).signal
    let done = 0
    setProgress({ done, total: nodes.length })
    const read = await eachAtMost(nodes, NODES_AT_ONCE, async (row): Promise<[NodeId, NodeRead]> => {
      const answer: NodeRead = row.skip === null ? await port.read(row.id, signal) : { state: "not_attempted", reason: row.skip }
      if (!signal.aborted) setProgress({ done: (done += 1), total: nodes.length })
      return [row.id, answer]
    }, signal)
    setProgress(null)
    return new Map(read)
  }

  const review = async () => {
    setCarried([])
    setSaved(NONE_SAVED)
    setStep("review")
    setReads(new Map())
    const fresh = await readAll(targets).catch(() => null)
    if (fresh !== null) setReads(fresh)
  }

  /** Writes to each of `nodes` that the review leaves a write for, keeping the results of every other node and the
   * items `earlier` says each node saved already. */
  const run = async (nodes: readonly TargetRow[], read: ReadonlyMap<NodeId, NodeRead>, kept: readonly NodeResult[], earlier: ReadonlyMap<NodeId, ItemResult[]>) => {
    if (port === null || operation === null) return
    const planned: NodeResult[] = []
    const writes: { row: TargetRow; read: ReadyRead }[] = []
    for (const row of nodes) {
      const answer = read.get(row.id)
      if (answer === undefined) continue
      const left = plannedResult(row, answer, replace, earlier.get(row.id))
      if (left !== null) planned.push(left)
      else if (answer.state === "ready") writes.push({ row, read: answer })
    }
    const id = (newestRun += 1)
    showing.current = id
    cancel.current?.abort()
    const signal = (cancel.current = new AbortController()).signal
    const shows = () => showing.current === id
    const title = operationTitle(operation)
    const names = operationNames(operation)
    const at = Date.now()
    let heard = [...kept, ...planned]
    const unanswered = new Map<NodeId, Unanswered>(writes.map(({ row }) => [row.id, "queued"]))
    const remember = () => {
      if (newestRun !== id) return
      const waiting = writes.flatMap(({ row }) => {
        const state = unanswered.get(row.id)
        return state === undefined ? [] : [{ label: row.label, outcome: state }]
      })
      onReceipt?.({ title, kind: operation.kind, names, at, nodes: [...heard.map(({ label, outcome }) => ({ label, outcome })), ...waiting] })
    }
    const report = () => {
      if (shows()) setResults(heard)
      remember()
    }
    const stop = () => {
      const never = writes.filter(({ row }) => unanswered.get(row.id) === "queued")
      for (const { row } of never) unanswered.delete(row.id)
      heard = [...heard, ...never.map(({ row }): NodeResult => ({ node: row.id, label: row.label, outcome: "not_sent", reason: NOT_SENT_DETAIL, items: [] }))]
      remember()
    }
    signal.addEventListener("abort", stop)
    setStep("results")
    setRunning(true)
    report()
    let done = 0
    setProgress({ done, total: writes.length })
    const fresh = new Map(read)
    try {
      await eachAtMost(writes, NODES_AT_ONCE, async ({ row, read: ready }) => {
        unanswered.set(row.id, "sending")
        remember()
        const written = await applyTo(port, row, ready, replace, signal, earlier.get(row.id))
        unanswered.delete(row.id)
        if (written.fresh) fresh.set(row.id, written.fresh)
        heard = [...heard, written.result]
        if (shows()) setProgress({ done: (done += 1), total: writes.length })
        report()
      }, signal)
    } catch {
      return
    } finally {
      signal.removeEventListener("abort", stop)
    }
    if (!shows()) return
    const order = new Map(rows.map((row, index) => [row.id, index]))
    setResults([...heard].sort((left, right) => (order.get(left.node) ?? 0) - (order.get(right.node) ?? 0)))
    setReads(fresh)
    setProgress(null)
    setRunning(false)
  }

  const apply = () => run(targets, read, carried, saved)

  /** The nodes Retry failed writes to again: each that failed, or got the change without an answer coming back. */
  const retryable = results.filter((result) => RETRIED.has(result.outcome))
  const changed = results.filter((result) => result.outcome === "changed")

  /** Writes each item a retryable node did not save again, against the revision its last saved write answered, else
   * the one the review read, so a node changed since, by someone else or by the write that went unanswered, saves
   * nothing and goes to Review changed nodes. */
  const retryFailed = () => {
    const resumed = new Map(read)
    for (const result of retryable) {
      const answer = read.get(result.node)
      if (answer?.state === "ready" && result.revision !== undefined) resumed.set(result.node, { ...answer, revision: result.revision })
    }
    return run(rows.filter((row) => retryable.some((result) => result.node === row.id)), resumed, results.filter((result) => !RETRIED.has(result.outcome)), savedItems(retryable))
  }

  /** Goes back to the review with only the nodes that changed under the write, as they read now, and only the items
   * they did not save, keeping the results of the rest for the next run. */
  const reviewChanged = () => {
    setChosen(new Set(changed.map((result) => result.node)))
    setCarried(results.filter((result) => result.outcome !== "changed"))
    setSaved(savedItems(changed))
    setStep("review")
  }

  return {
    operation, pick, step, setStep, rows, targets, chosen, choose, chooseAll, query, setQuery,
    reads, review, replace, setReplace, apply, results, retryable, changed, retryFailed, reviewChanged, progress, running,
  }
}

export type BulkFlow = ReturnType<typeof useBulkApply>

/** What a source node offers to copy: its settings, or its accounts. */
export type SourceView =
  | { state: "loading" }
  | { state: "failed"; message: string }
  | { state: "settings"; schema: SettingsSchema; reply: SettingsReply }
  | { state: "providerAccounts"; providerAccounts: ProviderAccounts }

/** The settings or the accounts of `source`, read each time it changes. */
export function useBulkSource(kind: BulkOperation["kind"], source: NodeId | null): SourceView {
  const settings = useApp((state) => state.settingsClient)
  const providerAccounts = useApp((state) => state.providerAccountsClient)
  const [view, setView] = useState<SourceView>({ state: "loading" })
  useEffect(() => {
    if (source === null) return
    const cancel = new AbortController()
    const { signal } = cancel
    setView({ state: "loading" })
    const read = async (): Promise<SourceView> => {
      if (kind === "strategy") return { state: "providerAccounts", providerAccounts: await providerAccounts.list(source, signal) }
      if (!(await settings.operations(source, signal)).includes(READ_OPERATION)) return { state: "failed", message: SETTINGS_TOO_OLD }
      const [schema, reply] = await Promise.all([settings.schema(source, signal), settings.read(source, undefined, signal)])
      return { state: "settings", schema, reply }
    }
    read().then(
      (answer) => { if (!signal.aborted) setView(answer) },
      (error: unknown) => { if (!signal.aborted) setView({ state: "failed", message: errorMessage(error) }) },
    )
    return () => cancel.abort()
  }, [kind, source, settings, providerAccounts])
  return view
}
