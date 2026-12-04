import { useCallback, useEffect, useState } from "react"

import { Refused } from "@/lib/api"
import type { AssignmentChange, AssignmentsReply, HubResource, NodeHolding, NodeOutcome } from "@/hub-accounts/api"
import { listedNodes, useApp } from "@/store"

const STALE_STATUS = 412

/** Where the Manage nodes flow stands: choosing nodes, checking the plan, or reading what the hub did. */
export type ManageStep = "targets" | "review" | "results"

/** One paired node as the flow shows it for one resource. */
export interface NodeRow {
  id: string
  label: string
  online: boolean
  managed: boolean
  holds: boolean
  /** It holds the endpoint without its key. */
  keyless: boolean
  /** The node's own code for refusing this resource, once it refused it. */
  refused?: string
}

/** What saving would change: the nodes that gain the resource and those that lose it. */
export interface Plan {
  add: NodeRow[]
  remove: NodeRow[]
}

const SHORT_ID = 8
const messageOf = (error: unknown) => (error instanceof Error ? error.message : String(error))

function heldBy(holding: NodeHolding, resource: HubResource) {
  if (resource.kind === "account") return holding.accounts.find((held) => held.provider === resource.provider && held.account === resource.account && (held.keyless ?? false) === (resource.keyless ?? false))
  if (resource.kind === "mcp") return holding.mcp?.find((held) => held.name === resource.name)
  return holding.endpoints.find((held) => held.class === resource.class && held.name === resource.name)
}

function refusalOf(holding: NodeHolding, resource: HubResource) {
  if (resource.kind === "account") return holding.refused?.find((refusal) => refusal.slug === resource.provider)?.code
  if (resource.kind === "mcp") return holding.refused_mcp?.find((refusal) => refusal.name === resource.name)?.code
  return holding.refused_endpoints?.find((refusal) => refusal.class === resource.class && refusal.name === resource.name)?.code
}

/** Each paired node of `reply` as a row for `resource`, by label. */
export function rowsOf(reply: AssignmentsReply, resource: HubResource, online: (node: string) => boolean): NodeRow[] {
  return reply.nodes
    .map((holding) => {
      const held = heldBy(holding, resource)
      return { id: holding.node, label: holding.label, online: online(holding.node), managed: holding.managed, holds: held !== undefined, keyless: held?.keyless === true, refused: refusalOf(holding, resource) }
    })
    .sort((left, right) => left.label.localeCompare(right.label) || left.id.localeCompare(right.id))
}

/** Whether the user may change `row`: a node that holds the resource can always lose it, and one the hub manages can
 * gain it while the hub may lend it and the node never refused it. */
export const changeable = (row: NodeRow, lendable: boolean) => row.holds || (row.managed && lendable && row.refused === undefined)

/** The rows whose label or id holds every word of `query`. */
export function matching(rows: readonly NodeRow[], query: string): NodeRow[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  return rows.filter((row) => words.every((word) => `${row.label} ${row.id}`.toLowerCase().includes(word)))
}

/** What `edits` change of `rows`: an edit that matches what a node holds now changes nothing. */
export function planOf(rows: readonly NodeRow[], edits: ReadonlyMap<string, boolean>): Plan {
  const wanted = (row: NodeRow) => edits.get(row.id) ?? row.holds
  return { add: rows.filter((row) => wanted(row) && !row.holds), remove: rows.filter((row) => !wanted(row) && row.holds) }
}

/** The edits that make `plan`: each node it gives the resource to or takes it off, and no other. */
const editsOf = (plan: Plan): ReadonlyMap<string, boolean> =>
  new Map([...plan.add.map((row) => [row.id, true] as const), ...plan.remove.map((row) => [row.id, false] as const)])

/** `edits` with `row` set to `on`, kept only while that differs from what the node holds. */
function edited(edits: ReadonlyMap<string, boolean>, row: NodeRow, on: boolean): Map<string, boolean> {
  const next = new Map(edits)
  if (on === row.holds) next.delete(row.id)
  else next.set(row.id, on)
  return next
}

/** The labels of the nodes whose hold on `resource` differs between two reads. */
export function movedBetween(before: AssignmentsReply, after: AssignmentsReply, resource: HubResource): string[] {
  const held = (reply: AssignmentsReply) => new Map(reply.nodes.map((holding) => [holding.node, heldBy(holding, resource) !== undefined]))
  const was = held(before)
  return after.nodes.filter((holding) => (was.get(holding.node) ?? false) !== (heldBy(holding, resource) !== undefined)).map((holding) => holding.label)
}

/** Which nodes may use `resource`, changed for many nodes in one save while `open`. Edits are kept as what the user
 * changed, never as a whole list, so a save after a conflict sends only the nodes the refused save would have changed,
 * against what the hub holds now. A conflict reads the list again, names the nodes that moved, and goes back to
 * review. `onChanged` hears each save that changed something. */
export function useManageNodes(resource: HubResource, open: boolean, onChanged?: () => void) {
  const client = useApp((state) => state.hubAccountsClient)
  const listed = useApp(listedNodes)
  const [reply, setReply] = useState<AssignmentsReply | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [edits, setEdits] = useState<ReadonlyMap<string, boolean>>(new Map())
  const [query, setQuery] = useState("")
  const [step, setStep] = useState<ManageStep>("targets")
  const [results, setResults] = useState<NodeOutcome[]>([])
  const [submitted, setSubmitted] = useState<ReadonlyMap<string, boolean>>(new Map())
  const [saving, setSaving] = useState(false)
  const [saveFailure, setSaveFailure] = useState<string | null>(null)
  const [moved, setMoved] = useState<string[] | null>(null)

  useEffect(() => {
    if (!open) return
    const cancel = new AbortController()
    setReply(null)
    setFailure(null)
    setEdits(new Map())
    setQuery("")
    setStep("targets")
    setResults([])
    setSaveFailure(null)
    setMoved(null)
    client.assignments(cancel.signal).then(
      (read) => { if (!cancel.signal.aborted) setReply(read) },
      (error: unknown) => { if (!cancel.signal.aborted) setFailure(messageOf(error)) },
    )
    return () => cancel.abort()
  }, [client, open])

  const online = useCallback((node: string) => listed.find((linked) => linked.id === node)?.online ?? false, [listed])
  const rows = reply === null ? [] : rowsOf(reply, resource, online)
  const plan = planOf(rows, edits)
  const chosen = (row: NodeRow) => edits.get(row.id) ?? row.holds
  const label = (node: string) => reply?.nodes.find((holding) => holding.node === node)?.label ?? node.slice(0, SHORT_ID)

  const choose = (row: NodeRow, on: boolean) => setEdits(edited(edits, row, on))

  /** Chooses every changeable row matching the search, or none of them once all are chosen. */
  const chooseMatching = (lendable: boolean) => {
    const shown = matching(rows, query).filter((row) => changeable(row, lendable))
    const on = !shown.every(chosen)
    setEdits(shown.reduce((next, row) => edited(next, row, on), new Map(edits)))
  }

  const submit = async (wanted: ReadonlyMap<string, boolean>) => {
    if (reply === null) return
    const planned = planOf(rows, wanted)
    const delta = editsOf(planned)
    const change: AssignmentChange = { resource, add: planned.add.map((row) => ({ node: row.id })), remove: planned.remove.map((row) => ({ node: row.id })) }
    setSaving(true)
    setSaveFailure(null)
    try {
      const answer = await client.changeAssignments(reply.revision, [change])
      setReply(answer)
      setResults(answer.results ?? [])
      setSubmitted(delta)
      setEdits(new Map())
      setMoved(null)
      setStep("results")
      onChanged?.()
    } catch (error) {
      if (error instanceof Refused && error.status === STALE_STATUS) {
        try {
          const fresh = await client.assignments()
          setMoved(movedBetween(reply, fresh, resource))
          setReply(fresh)
          setEdits(delta)
          setStep("review")
        } catch (reread) {
          setSaveFailure(messageOf(reread))
        }
      } else {
        setSaveFailure(messageOf(error))
      }
    } finally {
      setSaving(false)
    }
  }

  const failed = results.filter((result) => result.outcome === "refused")
  /** Sends again what the last save wanted for each node it refused. */
  const retryFailed = () => submit(new Map(failed.flatMap((result) => (submitted.has(result.node) ? [[result.node, submitted.get(result.node) === true] as const] : []))))

  return { reply, failure, rows, plan, chosen, label, choose, chooseMatching, query, setQuery, step, setStep, save: () => submit(edits), retryFailed, results, failed, saving, saveFailure, moved }
}
