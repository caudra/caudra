import { useEffect, useRef, useState } from "react"

import type { Accounts } from "@/accounts/api"
import { eachAtMost, NODES_AT_ONCE } from "@/accounts/fleet"
import { applyTo, bulkPort, operationTitle, plannedResult, SETTINGS_TOO_OLD, targetRows, type BulkOperation, type BulkPort, type NodeRead, type TargetRow } from "@/bulk/apply"
import type { NodeResult, Receipt } from "@/bulk/outcomes"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import { READ_OPERATION, type SettingsReply, type SettingsSchema } from "@/settings/api"
import { hubName, listedNodes, useApp } from "@/store"

/** Where the flow stands: choosing what to copy, choosing nodes, checking each node, or reading what each did. */
export type BulkStep = "what" | "targets" | "review" | "results"

const wait = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms))

/** How far a read or a write over many nodes got. */
export interface Progress {
  done: number
  total: number
}

/**
 * Copies one node-owned value to many nodes while `open`, once: each chosen node is read first, the review shows what
 * each holds and what it would hold, and a write goes to each node that takes it against the revision read there, at
 * most [`NODES_AT_ONCE`] at a time. A node offline or not managed is never attempted, and nothing waits for it. A node
 * that changed in between is read again and shown, never written over. `initial` is the operation, or null to choose
 * one first, and `preset` the nodes chosen at the start. `onReceipt` hears how the run stands after each node.
 */
export function useBulkApply(initial: BulkOperation | null, open: boolean, preset: readonly NodeId[] = [], onReceipt?: (receipt: Receipt) => void, pause = wait) {
  const settings = useApp((state) => state.settingsClient)
  const accounts = useApp((state) => state.accountsClient)
  const writer = useApp((state) => state.accountsWriter)
  const hub = useApp(hubName)
  const listed = useApp(listedNodes)
  const [operation, setOperation] = useState<BulkOperation | null>(initial)
  const [step, setStep] = useState<BulkStep>(initial === null ? "what" : "targets")
  const [chosen, setChosen] = useState<ReadonlySet<NodeId>>(new Set(preset))
  const [query, setQuery] = useState("")
  const [reads, setReads] = useState<ReadonlyMap<NodeId, NodeRead>>(new Map())
  const [replace, setReplace] = useState(false)
  const [results, setResults] = useState<NodeResult[]>([])
  const [carried, setCarried] = useState<NodeResult[]>([])
  const [progress, setProgress] = useState<Progress | null>(null)
  const [running, setRunning] = useState(false)
  const cancel = useRef<AbortController | null>(null)

  useEffect(() => {
    if (!open) return
    setOperation(initial)
    setStep(initial === null ? "what" : "targets")
    setChosen(new Set(preset))
    setQuery("")
    setReads(new Map())
    setReplace(false)
    setResults([])
    setCarried([])
    setProgress(null)
    return () => cancel.current?.abort()
  }, [open])

  const rows = targetRows(hub, listed, operation?.source ?? null)
  const port: BulkPort | null = operation === null ? null : bulkPort(operation, { settings, accounts, writer }, pause)
  const targets = rows.filter((row) => chosen.has(row.id))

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
      setProgress({ done: (done += 1), total: nodes.length })
      return [row.id, answer]
    }, signal)
    setProgress(null)
    return new Map(read)
  }

  const review = async () => {
    setCarried([])
    setStep("review")
    setReads(new Map())
    try {
      setReads(await readAll(targets))
    } catch {
      setProgress(null)
    }
  }

  /** Writes to each of `nodes` that the review leaves a write for, keeping the results of every other node. */
  const run = async (nodes: readonly TargetRow[], read: ReadonlyMap<NodeId, NodeRead>, kept: readonly NodeResult[]) => {
    if (port === null || operation === null) return
    const planned: NodeResult[] = []
    const writes: { row: TargetRow; read: Extract<NodeRead, { state: "ready" }> }[] = []
    for (const row of nodes) {
      const answer = read.get(row.id)
      if (answer === undefined) continue
      const left = plannedResult(row, answer, replace)
      if (left !== null) planned.push(left)
      else if (answer.state === "ready") writes.push({ row, read: answer })
    }
    const title = operationTitle(operation)
    const at = Date.now()
    let shown = [...kept, ...planned]
    const report = () => {
      setResults(shown)
      const heard = new Set(shown.map((result) => result.node))
      onReceipt?.({
        title,
        at,
        nodes: [...shown.map(({ label, outcome }) => ({ label, outcome })), ...writes.filter(({ row }) => !heard.has(row.id)).map(({ row }) => ({ label: row.label, outcome: "pending" as const }))],
      })
    }
    setStep("results")
    setRunning(true)
    report()
    let done = 0
    setProgress({ done, total: writes.length })
    const fresh = new Map(read)
    await eachAtMost(writes, NODES_AT_ONCE, async ({ row, read: ready }) => {
      const written = await applyTo(port, row, ready)
      if (written.fresh) fresh.set(row.id, written.fresh)
      shown = [...shown, written.result]
      setProgress({ done: (done += 1), total: writes.length })
      report()
    })
    const order = new Map(rows.map((row, index) => [row.id, index]))
    shown = [...shown].sort((left, right) => (order.get(left.node) ?? 0) - (order.get(right.node) ?? 0))
    setResults(shown)
    setReads(fresh)
    setProgress(null)
    setRunning(false)
  }

  const apply = () => run(targets, reads, carried)

  const failed = results.filter((result) => result.outcome === "failed")
  const changed = results.filter((result) => result.outcome === "changed")

  /** Reads each failed node again, then writes to the ones that still take it. */
  const retryFailed = async () => {
    const again = rows.filter((row) => failed.some((result) => result.node === row.id))
    const kept = results.filter((result) => result.outcome !== "failed")
    setRunning(true)
    try {
      const read = await readAll(again)
      setReads(new Map([...reads, ...read]))
      await run(again, read, kept)
    } catch {
      setRunning(false)
    }
  }

  /** Goes back to the review with only the nodes that changed under the write, as they read now, keeping the
   * results of the rest for the next run. */
  const reviewChanged = () => {
    setChosen(new Set(changed.map((result) => result.node)))
    setCarried(results.filter((result) => result.outcome !== "changed"))
    setStep("review")
  }

  return {
    operation, pick, step, setStep, rows, targets, chosen, choose, chooseAll, query, setQuery,
    reads, review, replace, setReplace, apply, results, failed, changed, retryFailed, reviewChanged, progress, running,
  }
}

export type BulkFlow = ReturnType<typeof useBulkApply>

/** What a source node offers to copy: its settings, or its accounts. */
export type SourceView =
  | { state: "loading" }
  | { state: "failed"; message: string }
  | { state: "settings"; schema: SettingsSchema; reply: SettingsReply }
  | { state: "accounts"; accounts: Accounts }

/** The settings or the accounts of `source`, read each time it changes. */
export function useBulkSource(kind: BulkOperation["kind"], source: NodeId | null): SourceView {
  const settings = useApp((state) => state.settingsClient)
  const accounts = useApp((state) => state.accountsClient)
  const [view, setView] = useState<SourceView>({ state: "loading" })
  useEffect(() => {
    if (source === null) return
    const cancel = new AbortController()
    const { signal } = cancel
    setView({ state: "loading" })
    const read = async (): Promise<SourceView> => {
      if (kind === "strategy") return { state: "accounts", accounts: await accounts.list(source, signal) }
      if (!(await settings.operations(source, signal)).includes(READ_OPERATION)) return { state: "failed", message: SETTINGS_TOO_OLD }
      const [schema, reply] = await Promise.all([settings.schema(source, signal), settings.read(source, undefined, signal)])
      return { state: "settings", schema, reply }
    }
    read().then(
      (answer) => { if (!signal.aborted) setView(answer) },
      (error: unknown) => { if (!signal.aborted) setView({ state: "failed", message: errorMessage(error) }) },
    )
    return () => cancel.abort()
  }, [kind, source, settings, accounts])
  return view
}
