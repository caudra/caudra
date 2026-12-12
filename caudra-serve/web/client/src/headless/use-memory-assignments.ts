import { useEffect, useState } from "react"

import { memoryRefusal } from "@/headless/use-memory-collections"
import { shortNodeId } from "@/lib/node-id"
import { refusedStale } from "@/headless/use-node-library"
import type { MemberResult, MemoryAssignments, MemoryNode } from "@/memory/api"
import { SELF_NODE } from "@/lib/node"
import { useApp } from "@/store"

/** Where the dialog stands: choosing nodes, or reading what the hub refused. */
export type AssignStep = "targets" | "results"

/** One paired node as the dialog shows it for one collection. */
export interface MemberRow extends MemoryNode {
  holds: boolean
}

/** Each paired node of `reply` as a row for `collection`, by label. */
export function memberRows(reply: MemoryAssignments, collection: string): MemberRow[] {
  const held = new Set(reply.assignments.find((assignment) => assignment.collection === collection)?.nodes)
  return reply.nodes
    .filter((node) => node.id !== SELF_NODE)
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

/** Which nodes sync shared collection `collection`, changed for many at once. A save answers what the hub
 * did for each node, and shows it when the hub refused one. A save against a catalog changed since reads it again and
 * keeps the same choices, said as such. */
export function useMemoryAssignments(collection: string) {
  const client = useApp((state) => state.memoryClient)
  const [reply, setReply] = useState<MemoryAssignments | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [edits, setEdits] = useState<ReadonlyMap<string, boolean>>(new Map())
  const [step, setStep] = useState<AssignStep>("targets")
  const [results, setResults] = useState<MemberResult[]>([])
  const [saving, setSaving] = useState(false)
  const [moved, setMoved] = useState(false)

  useEffect(() => {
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
  }, [client, collection])

  const rows = reply === null ? [] : memberRows(reply, collection)
  const plan = memberPlan(rows, edits)
  const hubHolds = reply?.assignments.find((assignment) => assignment.collection === collection)?.nodes.includes(SELF_NODE) ?? false
  const hubChosen = edits.get(SELF_NODE) ?? hubHolds
  const hubChanged = hubHolds !== hubChosen
  const label = (node: string) => reply?.nodes.find((row) => row.id === node)?.label ?? shortNodeId(node)
  const choose = (id: string, holds: boolean, on: boolean) => {
    setEdits((previous) => {
      const next = new Map(previous)
      if (on === holds) next.delete(id)
      else next.set(id, on)
      return next
    })
  }

  return {
    reply,
    failure,
    rows,
    plan,
    changes: plan.add.length + plan.remove.length + Number(hubChanged),
    hubChosen,
    hubChanged,
    chosen: (row: MemberRow) => edits.get(row.id) ?? row.holds,
    choose: (row: MemberRow, on: boolean) => choose(row.id, row.holds, on),
    chooseHub: (on: boolean) => choose(SELF_NODE, hubHolds, on),
    step,
    results,
    saving,
    moved,
    label,
    /** Saves the plan, answering what the hub did, or null when it did nothing. */
    save: async (): Promise<MemberResult[] | null> => {
      if (reply === null) return null
      setSaving(true)
      setFailure(null)
      try {
        const add = plan.add.map((row) => row.id)
        const remove = plan.remove.map((row) => row.id)
        if (hubChanged) (hubChosen ? add : remove).push(SELF_NODE)
        const answer = await client.assign(reply.revision, [{ collection, add, remove }])
        setResults(answer.results)
        setEdits(new Map())
        setMoved(false)
        if (showMemberResults(answer.results)) setStep("results")
        return answer.results
      } catch (error) {
        if (!refusedStale(error)) {
          setFailure(memoryRefusal(error))
          return null
        }
        try {
          setReply(await client.assignments())
          setMoved(true)
        } catch (reread) {
          setFailure(memoryRefusal(reread))
        }
        return null
      } finally {
        setSaving(false)
      }
    },
  }
}

export type MemoryAssignmentsFlow = ReturnType<typeof useMemoryAssignments>

export const showMemberResults = (results: readonly MemberResult[]) => results.some((result) => result.node === SELF_NODE || result.outcome === "refused")
