import { useState } from "react"

import type { BulkAction, BulkReply, BulkRequest, BulkResult, HubLibraryEntry, LibraryClient } from "@/library/api"
import { refusalWords, STALE_BULK } from "@/library/text"
import { libraryRefusal, refusedStale } from "@/headless/use-node-library"
import type { HubLibrary } from "@/headless/use-hub-library"
import { SELF_NODE } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"

/** Where a bulk action's dialog stands: choosing holders or confirming, waiting for the hub, or reading what it did. */
export type BulkStep = "choose" | "running" | "results"

/** One holder a bulk assign can reach: this hub, or a paired node, which only one this hub manages may gain. */
export interface HolderRow {
  id: string
  label: string
  online: boolean
  managed: boolean
}

/** What a bulk action did for one entry, as its results list it. */
export interface BulkRow {
  id: string
  name: string
  ok: boolean
  reason?: string
  holders: NonNullable<BulkResult["holders"]>
  fileDeleted: boolean
}

/** This hub when `withHub`, then every paired node not revoked, by label. */
export function holderRows(hub: string, nodes: readonly LinkedNode[], withHub: boolean): HolderRow[] {
  const paired = nodes
    .filter((node) => node.kind === "remote" && node.revoked_at === null)
    .map((node) => ({ id: node.id, label: node.label, online: node.online, managed: node.managed === true }))
    .sort((left, right) => left.label.localeCompare(right.label) || left.id.localeCompare(right.id))
  return [...(withHub ? [{ id: SELF_NODE, label: hub, online: true, managed: true }] : []), ...paired]
}

/** The request `action` sends for `entries`: the holders to assign or unassign, and each entry's revision to delete. */
export function bulkRequest(action: BulkAction, entries: readonly HubLibraryEntry[], holders: readonly string[]): BulkRequest {
  const ids = entries.map((entry) => entry.id)
  if (action === "assign" || action === "unassign") return { action, ids, holders: [...holders] }
  if (action === "delete") return { action, ids, revisions: Object.fromEntries(entries.map((entry) => [entry.id, entry.revision])) }
  return { action, ids }
}

/** Why a bulk action failed for one entry, in plain words where its kind has them. */
export const bulkReason = (result: BulkResult) => (result.ok ? undefined : refusalWords(result.kind) ?? result.error ?? result.kind)

/** Each result of `reply` with the name of its entry. */
export function bulkRows(reply: BulkReply, entries: readonly { id: string; name: string }[]): BulkRow[] {
  return reply.results.map((result) => ({
    id: result.id,
    name: entries.find((entry) => entry.id === result.id)?.name ?? result.id,
    ok: result.ok,
    ...(result.ok ? {} : { reason: bulkReason(result) }),
    holders: result.holders ?? [],
    fileDeleted: result.file_deleted === true,
  }))
}

/** Assigns `ids` to `holders` against the library as it reads now, reading it again once if it changed in between. */
export async function assignAfter(client: LibraryClient, ids: readonly string[], holders: readonly string[]): Promise<BulkReply> {
  const request: BulkRequest = { action: "assign", ids: [...ids], holders: [...holders] }
  try {
    return await client.hubBulk((await client.hub()).revision, request)
  } catch (error) {
    if (!refusedStale(error)) throw error
    return client.hubBulk((await client.hub()).revision, request)
  }
}

/** The entries chosen on the hub library page, and one bulk action at a time over them: choose holders or confirm,
 * send it against the library revision the page read, then read what it did for each entry. A library changed since
 * says so and reads it again, changing nothing. */
export function useLibraryBulk(library: HubLibrary) {
  const client = library.client
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set())
  const [action, setAction] = useState<BulkAction | null>(null)
  const [step, setStep] = useState<BulkStep>("choose")
  const [holders, setHolders] = useState<ReadonlySet<string>>(new Set())
  const [rows, setRows] = useState<BulkRow[]>([])
  const [failure, setFailure] = useState<string | null>(null)
  const listed = library.reply?.entries ?? []
  const entries = listed.filter((entry) => chosen.has(entry.id))
  const ownCount = entries.filter((entry) => entry.source === "own").length

  const choose = (ids: readonly string[], on: boolean) => {
    const next = new Set(chosen)
    for (const id of ids) {
      if (on) next.add(id)
      else next.delete(id)
    }
    setChosen(next)
  }

  const run = async (running: BulkAction, picked: ReadonlySet<string>) => {
    if (library.reply === null) return
    setStep("running")
    setFailure(null)
    try {
      const reply = await client.hubBulk(library.reply.revision, bulkRequest(running, entries, [...picked]))
      library.applyRevision(reply.library_revision)
      setRows(bulkRows(reply, entries))
      library.sawSameNames(reply.same_name_on_node ?? [])
      setStep("results")
      if (running === "delete") choose(reply.results.filter((result) => result.ok).map((result) => result.id), false)
    } catch (error) {
      setFailure(refusedStale(error) ? STALE_BULK : libraryRefusal(error))
      setStep("choose")
    } finally {
      await library.reload()
    }
  }

  const start = (next: BulkAction) => {
    setAction(next)
    setHolders(new Set())
    setRows([])
    setFailure(null)
    setStep("choose")
    if ((next === "all_nodes_on" && ownCount === 0) || next === "all_nodes_off") void run(next, new Set())
  }

  return {
    chosen,
    entries,
    ownCount,
    choose,
    clear: () => setChosen(new Set()),
    action,
    step,
    holders,
    setHolders,
    rows,
    failure,
    start,
    run: () => (action === null ? Promise.resolve() : run(action, holders)),
    close: () => setAction(null),
  }
}

export type LibraryBulk = ReturnType<typeof useLibraryBulk>
