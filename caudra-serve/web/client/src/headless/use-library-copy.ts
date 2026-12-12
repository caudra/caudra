import { useEffect, useRef, useState } from "react"

import { targetRows, type TargetRow } from "@/bulk/apply"
import { eachAtMost, NODES_AT_ONCE } from "@/provider-accounts/fleet"
import { LIBRARY_WRITE_OPERATION, type LibraryClient, type LibraryKind, type SentFile } from "@/library/api"
import { COPY_STOPPED, NO_LIBRARY_WRITE } from "@/library/text"
import { libraryRefusal } from "@/headless/use-node-library"
import { sentFiles } from "@/headless/use-library-editor"
import type { NodeId } from "@/lib/node"
import type { SettingsClient } from "@/settings/api"
import { hubName, listedNodes, useApp } from "@/store"

/** Where the flow stands: choosing nodes, checking what each holds, or reading what each did. */
export type CopyStep = "targets" | "review" | "results"

/** What a review read of one target: the revision of its own entry of the name, null for none, and whether a copy
 * starts its own skills folder, or why the copy skips it. */
export type TargetCheck =
  | { state: "ready"; existing: string | null; startsFolder: boolean }
  | { state: "skipped"; reason: string }

export interface CopyResult {
  node: NodeId
  label: string
  outcome: "created" | "replaced" | "failed" | "skipped"
  reason?: string
}

/** What `row` holds of `kind` `name`, read through `client`, or why a copy skips it. */
export async function checkTarget(client: LibraryClient, settings: SettingsClient, row: TargetRow, kind: LibraryKind, name: string, signal?: AbortSignal): Promise<TargetCheck> {
  if (row.skip !== null) return { state: "skipped", reason: row.skip }
  try {
    if (!(await settings.operations(row.id, signal)).includes(LIBRARY_WRITE_OPERATION)) return { state: "skipped", reason: NO_LIBRARY_WRITE }
    const reply = await client.read(row.id, signal)
    const existing = reply[kind].own.find((entry) => entry.name === name)
    return { state: "ready", existing: existing?.revision ?? null, startsFolder: kind === "skills" && !reply.directories.skills.exists }
  } catch (error) {
    return { state: "skipped", reason: libraryRefusal(error) }
  }
}

/** Writes `files` as `name` on the checked `row`: over its own entry at the revision the review read, else as new. */
export async function copyTo(client: LibraryClient, row: TargetRow, check: TargetCheck, kind: LibraryKind, name: string, files: SentFile[]): Promise<CopyResult> {
  const result = { node: row.id, label: row.label }
  if (check.state === "skipped") return { ...result, outcome: "skipped", reason: check.reason }
  try {
    if (check.existing === null) await client.create(row.id, kind, name, files)
    else await client.replace(row.id, kind, name, check.existing, files)
    return { ...result, outcome: check.existing === null ? "created" : "replaced" }
  } catch (error) {
    return { ...result, outcome: "failed", reason: libraryRefusal(error) }
  }
}

export interface CopyOptions {
  /** Hears each node's result as soon as it settles, before the rest. */
  settle: (result: CopyResult) => void
  /** Starts no further node. Writes already sent still settle, and every node never started settles as skipped. */
  signal?: AbortSignal
}

/** Copies to each of `targets` as checked in `checks`, at most [`NODES_AT_ONCE`] at a time. */
export async function copyToEach(client: LibraryClient, targets: readonly TargetRow[], checks: ReadonlyMap<NodeId, TargetCheck>, kind: LibraryKind, name: string, files: SentFile[], { settle, signal }: CopyOptions): Promise<void> {
  const started = new Set<NodeId>()
  try {
    await eachAtMost(targets, NODES_AT_ONCE, async (row) => {
      started.add(row.id)
      settle(await copyTo(client, row, checks.get(row.id) ?? { state: "skipped", reason: NO_LIBRARY_WRITE }, kind, name, files))
    }, signal)
  } catch (error) {
    if (!signal?.aborted) throw error
    for (const row of targets) if (!started.has(row.id)) settle({ node: row.id, label: row.label, outcome: "skipped", reason: COPY_STOPPED })
  }
}

/** Copies `source`'s own entry `name` of `kind` to many nodes while `open`: choose the nodes, review what each holds of
 * the name, then write to each at most [`NODES_AT_ONCE`] at a time. A node offline, not managed, or unable to change its
 * library is skipped. A node's own entry of the name is replaced only at the revision the review read. Each node's
 * result lands in `results` as it settles. */
export function useLibraryCopy(source: NodeId, kind: LibraryKind, name: string, open: boolean) {
  const client = useApp((state) => state.libraryClient)
  const settings = useApp((state) => state.settingsClient)
  const hub = useApp(hubName)
  const listed = useApp(listedNodes)
  const [step, setStep] = useState<CopyStep>("targets")
  const [chosen, setChosen] = useState<ReadonlySet<NodeId>>(new Set())
  const [checks, setChecks] = useState<ReadonlyMap<NodeId, TargetCheck> | null>(null)
  const [files, setFiles] = useState<SentFile[] | null>(null)
  const [results, setResults] = useState<CopyResult[]>([])
  const [failure, setFailure] = useState<string | null>(null)
  const [running, setRunning] = useState(false)
  const cancel = useRef<AbortController | null>(null)

  useEffect(() => {
    if (!open) return
    setStep("targets")
    setChosen(new Set())
    setChecks(null)
    setFiles(null)
    setResults([])
    setFailure(null)
    setRunning(false)
    return () => cancel.current?.abort()
  }, [open])

  const rows = targetRows(hub, listed, source)
  const targets = rows.filter((row) => chosen.has(row.id))
  const choose = (row: TargetRow, on: boolean) => {
    const next = new Set(chosen)
    if (on) next.add(row.id)
    else next.delete(row.id)
    setChosen(next)
  }

  /** Reads the entry and each chosen node's library, for the review. */
  const review = async () => {
    cancel.current?.abort()
    const signal = (cancel.current = new AbortController()).signal
    setStep("review")
    setChecks(null)
    setFailure(null)
    try {
      const entry = await client.entry(source, kind, name, signal)
      const read = await eachAtMost(targets, NODES_AT_ONCE, async (row) => [row.id, await checkTarget(client, settings, row, kind, name, signal)] as const, signal)
      setFiles(sentFiles(kind, entry.files.map((file) => ({ path: file.path, content: file.content ?? "", binary: file.binary, executable: file.executable })), name, name))
      setChecks(new Map(read))
    } catch (error) {
      if (!signal.aborted) setFailure(libraryRefusal(error))
    }
  }

  const apply = async () => {
    if (checks === null || files === null) return
    const signal = (cancel.current = new AbortController()).signal
    setResults([])
    setStep("results")
    setRunning(true)
    try {
      await copyToEach(client, targets, checks, kind, name, files, { signal, settle: (result) => setResults((settled) => [...settled, result]) })
    } finally {
      setRunning(false)
    }
  }

  return { rows, chosen, choose, targets, step, setStep, review, checks, failure, apply, running, results }
}

export type LibraryCopy = ReturnType<typeof useLibraryCopy>
