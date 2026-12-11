import { useRef, useState } from "react"

import { memoryRefusal } from "@/headless/use-memory-collections"
import type { MemoryCollectionPage } from "@/headless/use-memory-collection"
import type { BulkItem, BulkRequest, MemoryBulkResult, MemoryCatalog, MemoryClient, MemoryCollection, MemoryCollectionDetail, MemoryNode, MemoryNote, MemoryOwner } from "@/memory/api"
import { STALE_CATALOG } from "@/memory/text"
import { useApp } from "@/store"

/** The nodes that gain and lose notes moved from `source` to `target`: the target's members the source lacks, and
 * the other way round. */
export function accessChange(source: Pick<MemoryCollection, "members">, target: Pick<MemoryCollection, "members">): { gain: MemoryNode[]; lose: MemoryNode[] } {
  const ids = (collection: Pick<MemoryCollection, "members">) => new Set(collection.members.map((member) => member.id))
  const from = ids(source)
  const to = ids(target)
  return { gain: target.members.filter((member) => !from.has(member.id)), lose: source.members.filter((member) => !to.has(member.id)) }
}

/** The chosen names the target holds already. */
export const collisionsOf = (names: readonly string[], target: Pick<MemoryCollectionDetail, "notes">) => {
  const held = new Set(target.notes.map((note) => note.name))
  return names.filter((name) => held.has(name))
}

/** How a bulk action ended: what the machine did with each note, or why it did nothing. */
export type BulkReport = { results: MemoryBulkResult[] } | { failure: string }

const itemsOf = (collection: string, notes: readonly MemoryNote[]): BulkItem[] => notes.map((note) => ({ collection, name: note.name, revision: note.revision }))

/** Sends `request` against the catalog revision read. A catalog changed since changes nothing and says so. */
async function sendBulk(client: MemoryClient, owner: MemoryOwner, catalog: MemoryCatalog, request: BulkRequest): Promise<BulkReport> {
  try {
    return { results: await client.bulk(owner, catalog.revision, request) }
  } catch (error) {
    return { failure: memoryRefusal(error, STALE_CATALOG) }
  }
}

/** A move of some notes out of collection `from` while the catalog reads as `catalog`. The target picked is read at
 * once, to show the names it holds already, which stay where they are, and the nodes that gain or lose the notes. An
 * answer for a target no longer picked is dropped. `onDone` hears how the move ended and where it went. */
export function useMemoryMove(owner: MemoryOwner, from: string, catalog: MemoryCatalog | null, onDone: (report: BulkReport, to: string) => void) {
  const client = useApp((state) => state.memoryClient)
  const [notes, setNotes] = useState<readonly MemoryNote[] | null>(null)
  const [to, setTo] = useState<string | null>(null)
  const [target, setTarget] = useState<MemoryCollectionDetail | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [running, setRunning] = useState(false)
  const asked = useRef(0)
  const collisions = target === null || notes === null ? [] : collisionsOf(notes.map((note) => note.name), target)
  const movable = target === null ? [] : (notes ?? []).filter((note) => !collisions.includes(note.name))
  const source = catalog?.collections.find((collection) => collection.id === from)

  return {
    open: notes !== null,
    notes: notes ?? [],
    to,
    target,
    failure,
    running,
    loading: to !== null && target === null && failure === null,
    collisions,
    movable: movable.length,
    access: source !== undefined && target !== null ? accessChange(source, target) : null,
    start: (picked: readonly MemoryNote[]) => {
      asked.current += 1
      setNotes(picked)
      setTo(null)
      setTarget(null)
      setFailure(null)
    },
    close: () => {
      asked.current += 1
      setNotes(null)
    },
    pick: async (picked: string) => {
      const ask = ++asked.current
      setTo(picked)
      setTarget(null)
      setFailure(null)
      try {
        const read = await client.collection(owner, picked)
        if (ask === asked.current) setTarget(read)
      } catch (error) {
        if (ask === asked.current) setFailure(memoryRefusal(error))
      }
    },
    /** Moves the notes to the target read, never to one picked after it. */
    move: async () => {
      if (target === null || catalog === null || movable.length === 0) return
      setRunning(true)
      const report = await sendBulk(client, owner, catalog, { action: "move", to: target.id, items: itemsOf(from, movable) })
      setRunning(false)
      setNotes(null)
      onDone(report, target.id)
    },
  }
}

export type MemoryMove = ReturnType<typeof useMemoryMove>

/** The notes chosen on a collection's page, and one action at a time over them or over one note: a move, or a delete,
 * each sent against the catalog revision the page read. */
export function useMemoryBulk(owner: MemoryOwner, page: MemoryCollectionPage) {
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set())
  const [report, setReport] = useState<BulkReport | null>(null)
  const notes = page.detail?.notes ?? []
  const named = (names: readonly string[]) => notes.filter((note) => names.includes(note.name))

  const choose = (picked: readonly string[], on: boolean) => setChosen((current) => {
    const next = new Set(current)
    for (const name of picked) {
      if (on) next.add(name)
      else next.delete(name)
    }
    return next
  })

  const finish = (done: BulkReport) => {
    setReport(done)
    if ("results" in done) choose(done.results.filter((result) => result.outcome === "moved" || result.outcome === "deleted").map((result) => result.name), false)
    page.reload()
  }

  const move = useMemoryMove(owner, page.detail?.id ?? "", page.catalog, finish)

  return {
    chosen,
    selected: notes.filter((note) => chosen.has(note.name)),
    choose,
    clear: () => setChosen(new Set()),
    results: report !== null && "results" in report ? report.results : [],
    failure: report !== null && "failure" in report ? report.failure : null,
    move,
    startMove: (names: readonly string[]) => move.start(named(names)),
    remove: async (names: readonly string[]) => {
      const { detail, catalog } = page
      if (detail === null || catalog === null || names.length === 0) return
      setReport(null)
      finish(await sendBulk(page.client, owner, catalog, { action: "delete", items: itemsOf(detail.id, named(names)) }))
    },
  }
}

export type MemoryBulk = ReturnType<typeof useMemoryBulk>
