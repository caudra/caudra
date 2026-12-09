import { useState } from "react"

import { memoryRefusal } from "@/headless/use-memory-collections"
import type { MemoryCollectionPage } from "@/headless/use-memory-collection"
import type { BulkItem, MemoryBulkResult, MemoryCollection, MemoryCollectionDetail, MemoryNode, MemoryOwner } from "@/memory/api"
import { STALE_CATALOG } from "@/memory/text"

/** Where a bulk move stands: choosing the target, reviewing what it does, or waiting for the machine. */
export type MoveStep = "choose" | "review" | "running"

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

/** The notes chosen on a collection's page, and one bulk action over them at a time, sent against the catalog revision
 * the page read: a move to a collection chosen and reviewed first, its name collisions left where they are, or a
 * delete. A catalog changed since says so and reads the page again, changing nothing. */
export function useMemoryBulk(owner: MemoryOwner, page: MemoryCollectionPage) {
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set())
  const [moving, setMoving] = useState(false)
  const [step, setStep] = useState<MoveStep>("choose")
  const [to, setTo] = useState<string | null>(null)
  const [target, setTarget] = useState<MemoryCollectionDetail | null>(null)
  const [results, setResults] = useState<MemoryBulkResult[]>([])
  const [failure, setFailure] = useState<string | null>(null)
  const notes = (page.detail?.notes ?? []).filter((note) => chosen.has(note.name))
  const names = notes.map((note) => note.name)
  const collisions = target === null ? [] : collisionsOf(names, target)

  const choose = (picked: readonly string[], on: boolean) => {
    const next = new Set(chosen)
    for (const name of picked) {
      if (on) next.add(name)
      else next.delete(name)
    }
    setChosen(next)
  }

  const run = async (request: { action: "move"; to: string } | { action: "delete" }, skipped: readonly string[]) => {
    const { detail, catalog } = page
    if (detail === null || catalog === null) return
    const items: BulkItem[] = notes.filter((note) => !skipped.includes(note.name)).map((note) => ({ collection: detail.id, name: note.name, revision: note.revision }))
    if (items.length === 0) return
    setFailure(null)
    setResults([])
    setStep("running")
    try {
      const answered = await page.client.bulk(owner, catalog.revision, { ...request, items })
      setResults(answered)
      choose(answered.filter((result) => result.outcome === "moved" || result.outcome === "deleted").map((result) => result.name), false)
      setMoving(false)
    } catch (error) {
      setFailure(memoryRefusal(error, STALE_CATALOG))
      setMoving(false)
    } finally {
      setStep("choose")
      page.reload()
    }
  }

  return {
    chosen,
    notes,
    choose,
    clear: () => setChosen(new Set()),
    results,
    failure,
    moving,
    step,
    to,
    target,
    collisions,
    access: page.detail !== null && target !== null ? accessChange(page.detail, target) : null,
    startMove: () => {
      setMoving(true)
      setStep("choose")
      setTo(null)
      setTarget(null)
      setFailure(null)
    },
    setTo,
    /** Reads the target, to review what the move does. */
    review: async () => {
      if (to === null) return
      try {
        setTarget(await page.client.collection(owner, to))
        setStep("review")
      } catch (error) {
        setFailure(memoryRefusal(error))
      }
    },
    back: () => setStep("choose"),
    move: () => (to === null ? Promise.resolve() : run({ action: "move", to }, collisions)),
    remove: () => run({ action: "delete" }, []),
    close: () => setMoving(false),
  }
}

export type MemoryBulk = ReturnType<typeof useMemoryBulk>
