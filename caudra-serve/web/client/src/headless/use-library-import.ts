import { useEffect, useRef, useState } from "react"

import { targetRows, type TargetRow } from "@/bulk/apply"
import { eachAtMost, NODES_AT_ONCE } from "@/provider-accounts/fleet"
import { clashOf, hubExisting, planProblems, runEach, sharesName, suggestedName, type Existing, type Planned, type RunResult } from "@/library/clashes"
import { HUB_KIND, LIBRARY_KINDS, LIBRARY_READ_OPERATION, type LibraryClient, type LibraryKind, type LibraryReply } from "@/library/api"
import { NO_LIBRARY_READ } from "@/library/text"
import { assignAfter, bulkRows, type BulkRow } from "@/headless/use-library-bulk"
import { entryMatches, libraryRefusal } from "@/headless/use-node-library"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { hubName, listedNodes, useApp } from "@/store"

/** Where the import stands: choosing nodes, choosing their entries, settling clashes, choosing options, or reading
 * what each entry did. */
export type ImportStep = "nodes" | "entries" | "clashes" | "options" | "results"
export const IMPORT_STEP_ORDER: readonly ImportStep[] = ["nodes", "entries", "clashes", "options", "results"]

/** What to do with an entry whose name another holds: leave it, import it over the entry of the library it clashes
 * with, or import it under another name. */
export type ClashChoice = "skip" | "replace" | "rename"

/** One of a node's own entries the import offers. */
export interface ImportItem {
  key: string
  node: NodeId
  label: string
  kind: LibraryKind
  name: string
  description?: string | null
}

/** What one chosen entry clashes with: an entry the library lists, and the node whose entry of the name comes first. */
export interface ImportClash {
  existing?: Existing
  node?: string
}

export interface Resolution {
  choice: ClashChoice
  rename: string
}

/** How the import opens from a node's page: that node chosen, and every entry of its own once read. */
export interface ImportPreset {
  node: NodeId
  all: boolean
}

export const itemKey = (node: NodeId, kind: LibraryKind, name: string) => `${node}:${kind}:${name}`

/** The own entries each node of `rows` listed in `libraries`, node by node, then kind by kind, by name. */
export function importItems(rows: readonly TargetRow[], libraries: ReadonlyMap<NodeId, LibraryReply | string>): ImportItem[] {
  return rows.flatMap((row) => {
    const reply = libraries.get(row.id)
    if (reply === undefined || typeof reply === "string") return []
    return LIBRARY_KINDS.flatMap((kind) => [...reply[kind].own]
      .sort((left, right) => left.name.localeCompare(right.name))
      .map((entry) => ({ key: itemKey(row.id, kind, entry.name), node: row.id, label: row.label, kind, name: entry.name, description: entry.description })))
  })
}

/** What each of `items` clashes with, by key: an entry of `existing` it may not sit beside, or an earlier item of the
 * same name, which keeps it. */
export function importClashes(items: readonly ImportItem[], existing: readonly Existing[]): Map<string, ImportClash> {
  const clashes = new Map<string, ImportClash>()
  items.forEach((item, index) => {
    const library = clashOf(item.kind, item.name, existing, true)
    const earlier = items.slice(0, index).find((other) => other.name === item.name && sharesName(other.kind, item.kind, true))
    if (library !== undefined || earlier !== undefined) clashes.set(item.key, { ...(library ? { existing: library } : {}), ...(earlier ? { node: earlier.label } : {}) })
  })
  return clashes
}

/** Whether an item may replace what it clashes with: an entry of the library of its own kind. */
export const canReplace = (item: ImportItem, clash: ImportClash) => clash.existing?.kind === item.kind

/** `choice` for `item`, or Skip where it cannot replace, with a rename that names its node. */
export const resolutionFor = (item: ImportItem, clash: ImportClash, choice: ClashChoice): Resolution =>
  ({ choice: choice === "replace" && !canReplace(item, clash) ? "skip" : choice, rename: suggestedName(item.name, item.label) })

/** Each of `items` as the import saves it, its clash settled as `resolutions` say. */
export function importPlanned(items: readonly ImportItem[], clashes: ReadonlyMap<string, ImportClash>, resolutions: ReadonlyMap<string, Resolution>): Planned[] {
  return items.map((item) => {
    const clash = clashes.get(item.key)
    const base = { key: item.key, kind: item.kind, name: item.name, skip: false, replace: null }
    if (clash === undefined) return base
    const { choice, rename } = resolutions.get(item.key) ?? resolutionFor(item, clash, "skip")
    if (choice === "skip") return { ...base, skip: true }
    if (choice === "rename") return { ...base, name: rename.trim() }
    return { ...base, replace: clash.existing ?? null }
  })
}

/** Imports `item` as `planned` says: over the entry it replaces, else as new under its name, to every managed node as
 * `allNodes` says. */
export async function importOne(client: LibraryClient, item: ImportItem, planned: Planned, allNodes: boolean): Promise<RunResult> {
  if (planned.skip) return { key: item.key, outcome: "skipped" }
  try {
    const into = planned.replace
    const entry = into === null
      ? await client.importEntry(item.node, HUB_KIND[item.kind], item.name, { ...(planned.name === item.name ? {} : { rename: planned.name }), allNodes })
      : await client.importEntry(item.node, HUB_KIND[item.kind], item.name, { into: { id: into.id, revision: into.revision } })
    return { key: item.key, outcome: into === null ? "created" : "replaced", id: entry.id }
  } catch (error) {
    return { key: item.key, outcome: "failed", reason: libraryRefusal(error) }
  }
}

/** Imports many of the own entries of many nodes into the hub library while `open`: choose the nodes, then their
 * entries, settle each clash with the library or between nodes by skipping, replacing or renaming, choose whether the
 * new entries go to every managed node and whom to assign them to, then import each, at most [`NODES_AT_ONCE`] at a
 * time, each result landing as it settles, and assign the entries it made. */
export function useLibraryImport(open: boolean, preset?: ImportPreset) {
  const client = useApp((state) => state.libraryClient)
  const settings = useApp((state) => state.settingsClient)
  const hub = useApp(hubName)
  const listed = useApp(listedNodes)
  const [step, setStep] = useState<ImportStep>("nodes")
  const [readable, setReadable] = useState<ReadonlyMap<NodeId, boolean>>(new Map())
  const [nodes, setNodes] = useState<ReadonlySet<NodeId>>(new Set())
  const [libraries, setLibraries] = useState<ReadonlyMap<NodeId, LibraryReply | string> | null>(null)
  const [existing, setExisting] = useState<Existing[]>([])
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set())
  const [query, setQuery] = useState("")
  const [forAll, setForAllChoice] = useState<ClashChoice>("skip")
  const [resolutions, setResolutions] = useState<ReadonlyMap<string, Resolution>>(new Map())
  const [allNodes, setAllNodes] = useState(true)
  const [assignTo, setAssignTo] = useState<ReadonlySet<string>>(new Set())
  const [results, setResults] = useState<RunResult[]>([])
  const [assigned, setAssigned] = useState<BulkRow[] | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [running, setRunning] = useState(false)
  const cancel = useRef<AbortController | null>(null)

  const rows = targetRows(hub, listed, SELF_NODE)
  const rowIds = rows.map((row) => row.id).join(" ")
  useEffect(() => {
    if (!open) return
    setStep("nodes")
    setNodes(new Set(preset ? [preset.node] : []))
    setLibraries(null)
    setChosen(new Set())
    setQuery("")
    setForAllChoice("skip")
    setResolutions(new Map())
    setAllNodes(true)
    setAssignTo(new Set())
    setResults([])
    setAssigned(null)
    setFailure(null)
    setRunning(false)
    return () => cancel.current?.abort()
  }, [open, preset?.node])

  useEffect(() => {
    if (!open) return
    const stop = new AbortController()
    void eachAtMost(rowIds.split(" ").filter(Boolean) as NodeId[], NODES_AT_ONCE, async (node) => {
      const operations = await settings.operations(node, stop.signal).catch(() => [] as string[])
      if (!stop.signal.aborted) setReadable((current) => new Map(current).set(node, operations.includes(LIBRARY_READ_OPERATION)))
    }, stop.signal).catch(() => undefined)
    return () => stop.abort()
  }, [open, settings, rowIds])

  /** Why the import cannot read `row`, or null once it may. */
  const unavailable = (row: TargetRow) => row.skip ?? (readable.get(row.id) === false ? NO_LIBRARY_READ : null)
  const ready = (row: TargetRow) => unavailable(row) === null && readable.get(row.id) === true
  const chosenRows = rows.filter((row) => nodes.has(row.id) && ready(row))
  const items = libraries === null ? [] : importItems(chosenRows, libraries)
  const selected = items.filter((item) => chosen.has(item.key))
  const clashes = importClashes(selected, existing)
  const planned = importPlanned(selected, clashes, resolutions)
  const problems = planProblems(planned, existing, true)

  const chooseNode = (row: TargetRow, on: boolean) => {
    const next = new Set(nodes)
    if (on) next.add(row.id)
    else next.delete(row.id)
    setNodes(next)
  }

  const choose = (keys: readonly string[], on: boolean) => {
    const next = new Set(chosen)
    for (const key of keys) {
      if (on) next.add(key)
      else next.delete(key)
    }
    setChosen(next)
  }

  /** Reads the library and each chosen node's own entries. */
  const readEntries = async () => {
    cancel.current?.abort()
    const signal = (cancel.current = new AbortController()).signal
    setStep("entries")
    setLibraries(null)
    setFailure(null)
    try {
      const library = await client.hub(signal)
      const read = await eachAtMost(chosenRows, NODES_AT_ONCE, async (row) => {
        try {
          return [row.id, await client.read(row.id, signal)] as const
        } catch (error) {
          return [row.id, libraryRefusal(error)] as const
        }
      }, signal)
      const replies = new Map<NodeId, LibraryReply | string>(read)
      setExisting(hubExisting(library))
      setLibraries(replies)
      if (preset?.all) setChosen(new Set(importItems(chosenRows.filter((row) => row.id === preset.node), replies).map((item) => item.key)))
    } catch (error) {
      if (!signal.aborted) setFailure(libraryRefusal(error))
    }
  }

  const settleClashes = () => {
    setResolutions(new Map([...clashes].map(([key, clash]) => [key, resolutions.get(key) ?? resolutionFor(selected.find((item) => item.key === key)!, clash, forAll)])))
    setStep("clashes")
  }

  /** Sets every clash to `choice`, Skip where it cannot replace. */
  const setForAll = (choice: ClashChoice) => {
    setForAllChoice(choice)
    setResolutions(new Map([...clashes].map(([key, clash]) => {
      const item = selected.find((candidate) => candidate.key === key)!
      return [key, { ...resolutionFor(item, clash, choice), rename: resolutions.get(key)?.rename ?? suggestedName(item.name, item.label) }]
    })))
  }

  const resolve = (key: string, resolution: Resolution) => setResolutions(new Map(resolutions).set(key, resolution))

  const run = async () => {
    const signal = (cancel.current = new AbortController()).signal
    const plans = new Map(planned.map((plan) => [plan.key, plan]))
    setResults([])
    setAssigned(null)
    setFailure(null)
    setStep("results")
    setRunning(true)
    const settled: RunResult[] = []
    try {
      await runEach(selected, (item) => importOne(client, item, plans.get(item.key)!, allNodes), { signal, settle: (result) => { settled.push(result); setResults((current) => [...current, result]) } })
      const ids = settled.flatMap((result) => (result.id === undefined ? [] : [result.id]))
      if (assignTo.size > 0 && ids.length > 0 && !signal.aborted) {
        const names = settled.flatMap((result) => (result.id === undefined ? [] : [{ id: result.id, name: plans.get(result.key)?.replace?.name ?? plans.get(result.key)?.name ?? result.id }]))
        try {
          setAssigned(bulkRows(await assignAfter(client, ids, [...assignTo]), names))
        } catch (error) {
          setFailure(libraryRefusal(error))
        }
      }
    } finally {
      setRunning(false)
    }
  }

  return {
    rows, unavailable, ready, nodes, chooseNode, step, setStep, readEntries, libraries, items, chosen, choose, query, setQuery,
    matches: (item: ImportItem) => entryMatches(item, query) || entryMatches({ name: item.label }, query),
    inLibrary: (item: ImportItem) => clashOf(item.kind, item.name, existing, false) !== undefined,
    selected, clashes, resolutions, resolve, forAll, setForAll, settleClashes, planned, problems,
    allNodes, setAllNodes, assignTo, setAssignTo, run, running, results, assigned, failure,
  }
}

export type LibraryImport = ReturnType<typeof useLibraryImport>
