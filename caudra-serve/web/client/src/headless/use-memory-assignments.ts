import { useEffect, useState } from "react"

import { memoryRefusal } from "@/headless/use-memory-collections"
import { refusedStale } from "@/headless/use-node-library"
import type { MemberResult, MemoryAssignments, MemoryNode } from "@/memory/api"
import { useApp } from "@/store"

/** Where the dialog stands: choosing nodes, checking the plan, or reading what the hub did. */
export type AssignStep = "targets" | "review" | "results"

/** One paired node as the dialog shows it for one collection. */
export interface MemberRow extends MemoryNode {
  holds: boolean
}

/** Each paired node of `reply` as a row for `collection`, by label. */
export function memberRows(reply: MemoryAssignments, collection: string): MemberRow[] {
  const held = new Set(reply.assignments.find((assignment) => assignment.collection === collection)?.nodes)
  return reply.nodes
    .map((node) => ({ ...node, holds: held.has(node.id) }))
    .sort((left, right) => left.label.localeCompare(right.label) || left.id.localeCompare(right.id))
}

/** Whether the user may change `row`: a member can always leave, and a node joins only with the memory grant. */
export const changeable = (row: MemberRow) => row.holds || row.memory_allowed

/** The rows `edits` add and remove: an edit that matches what holds now changes nothing. */
export function memberPlan(rows: readonly MemberRow[], edits: ReadonlyMap<string, boolean>) {
  const wanted = (row: MemberRow) => edits.get(row.id) ?? row.holds
  return { add: rows.filter((row) => wanted(row) && !row.holds), remove: rows.filter((row) => !wanted(row) && row.holds) }
}

/** Which nodes sync shared collection `collection`, changed for many at once while `open`: choose, review, then read
 * what the hub did for each. A save against a catalog changed since reads it again and goes back to review with the
 * same choices, said as such. `onChanged` hears each save. */
export function useMemoryAssignments(collection: string, open: boolean, onChanged: () => void) {
  const client = useApp((state) => state.memoryClient)
  const [reply, setReply] = useState<MemoryAssignments | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [edits, setEdits] = useState<ReadonlyMap<string, boolean>>(new Map())
  const [step, setStep] = useState<AssignStep>("targets")
  const [results, setResults] = useState<MemberResult[]>([])
  const [saving, setSaving] = useState(false)
  const [moved, setMoved] = useState(false)

  useEffect(() => {
    if (!open) return
    const cancel = new AbortController()
    setReply(null)
    setFailure(null)
    setEdits(new Map())
    setStep("targets")
    setResults([])
    setMoved(false)
    client.assignments(cancel.signal).then(
      (read) => { if (!cancel.signal.aborted) setReply(read) },
      (error: unknown) => { if (!cancel.signal.aborted) setFailure(memoryRefusal(error)) },
    )
    return () => cancel.abort()
  }, [client, collection, open])

  const rows = reply === null ? [] : memberRows(reply, collection)
  const plan = memberPlan(rows, edits)
  const label = (node: string) => reply?.nodes.find((row) => row.id === node)?.label ?? node

  return {
    reply,
    failure,
    rows,
    plan,
    changes: plan.add.length + plan.remove.length,
    chosen: (row: MemberRow) => edits.get(row.id) ?? row.holds,
    choose: (row: MemberRow, on: boolean) => {
      const next = new Map(edits)
      if (on === row.holds) next.delete(row.id)
      else next.set(row.id, on)
      setEdits(next)
    },
    step,
    setStep,
    results,
    saving,
    moved,
    label,
    save: async () => {
      if (reply === null) return
      setSaving(true)
      setFailure(null)
      try {
        const answer = await client.assign(reply.revision, [{ collection, add: plan.add.map((row) => row.id), remove: plan.remove.map((row) => row.id) }])
        setResults(answer.results)
        setEdits(new Map())
        setMoved(false)
        setStep("results")
        onChanged()
      } catch (error) {
        if (!refusedStale(error)) return setFailure(memoryRefusal(error))
        try {
          setReply(await client.assignments())
          setMoved(true)
          setStep("review")
        } catch (reread) {
          setFailure(memoryRefusal(reread))
        }
      } finally {
        setSaving(false)
      }
    },
  }
}

export type MemoryAssignmentsFlow = ReturnType<typeof useMemoryAssignments>
