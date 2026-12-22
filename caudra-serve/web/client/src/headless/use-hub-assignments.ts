import { useCallback, useEffect, useState } from "react"

import { Refused } from "@/lib/api"
import { SELF_NODE, shortNodeId } from "@/lib/node"
import { libraryResourceId, type AssignmentChange, type AssignmentsReply, type HubResource, type NodeHolding, type NodeOutcome } from "@/hub-provider-accounts/api"
import { OUTCOME_LABELS, outcomeReason } from "@/hub-provider-accounts/text"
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
  /** The other entries of the same variable name the node holds, which giving it this one replaces. A node holds at
   * most one, but a switch takes off every one it lists. */
  held?: Sibling[]
}

/** Another of the hub's resources a node holds at most one of alongside this one: an env entry of the same name. */
export interface Sibling {
  id: string
  label: string
}

/** This hub's own row of the flow: whether its own sessions use the resource, which it sets apart from the nodes. */
export interface HubSide {
  /** Whether this hub uses it now. */
  on: boolean
  /** Whether the user may change that. */
  changeable: boolean
  /** Why the user may not change it, when they may not. */
  fixed?: string
  /** Sets whether this hub uses it, against what the page read. Without it, the hub holds the resource as one more
   * holder, `self`, which the same assignment change gives or takes, and `on` follows what the assignments read. */
  set?: (on: boolean) => Promise<HubSet>
  /** Reads again whether this hub uses it, once `set` found it changed. */
  reread?: () => Promise<unknown>
}

/** A library entry a change gave to holders that keep their own of its kind and name. */
export type SameName = NonNullable<AssignmentsReply["same_name_on_node"]>[number]

/** How setting this hub's own use ended: done, refused as changed since it was read, or refused with why. */
export type HubSet = { outcome: "done" } | { outcome: "stale" } | { outcome: "refused"; reason: string }

/** What a save did for this hub: set its own use to `on`, or was refused with why. */
export interface HubOutcome {
  on: boolean
  refused?: string
}

/** What saving would change: the nodes that gain the resource and those that lose it. */
export interface Plan {
  add: NodeRow[]
  remove: NodeRow[]
}

const messageOf = (error: unknown) => (error instanceof Error ? error.message : String(error))

function heldBy(holding: NodeHolding, resource: HubResource) {
  if (resource.kind === "provider_account") return holding.provider_accounts.find((held) => held.provider === resource.provider && held.provider_account === resource.provider_account && (held.keyless ?? false) === (resource.keyless ?? false))
  if (resource.kind === "mcp") return holding.mcp?.find((held) => held.name === resource.name)
  if (resource.kind === "variable") return holding.variables?.includes(resource.id) ? { keyless: false } : undefined
  if (resource.kind === "firewall_profile") return holding.firewall_profiles?.includes(resource.id) ? { keyless: false } : undefined
  if (resource.kind !== "endpoint") return holding.library?.includes(resource.id) ? { keyless: false } : undefined
  return holding.endpoints.find((held) => held.class === resource.class && held.name === resource.name)
}

function refusalOf(holding: NodeHolding, resource: HubResource) {
  if (resource.kind === "provider_account") return holding.refused?.find((refusal) => refusal.slug === resource.provider)?.code
  if (resource.kind === "mcp") return holding.refused_mcp?.find((refusal) => refusal.name === resource.name)?.code
  if (resource.kind === "variable") return holding.refused_variables?.find((refusal) => refusal.id === resource.id)?.code
  if (resource.kind !== "endpoint") return undefined
  return holding.refused_endpoints?.find((refusal) => refusal.class === resource.class && refusal.name === resource.name)?.code
}

/** Whether the hub itself, as `self`, holds `resource` in `read`: a library entry or a firewall profile. */
export function hubHolds(read: AssignmentsReply | null, resource: HubResource): boolean | undefined {
  if (resource.kind === "firewall_profile") return read?.hub_firewall_profiles?.includes(resource.id)
  return read?.hub_library?.includes(libraryResourceId(resource) ?? "")
}

/** Each paired node of `reply` as a row for `resource`, by label, with each of `siblings` it holds. */
export function rowsOf(reply: AssignmentsReply, resource: HubResource, online: (node: string) => boolean, siblings: readonly Sibling[] = []): NodeRow[] {
  return reply.nodes
    .map((holding) => {
      const held = heldBy(holding, resource)
      const heldSiblings = siblings.filter((other) => holding.variables?.includes(other.id))
      return {
        id: holding.node, label: holding.label, online: online(holding.node), managed: holding.managed, holds: held !== undefined, keyless: held?.keyless === true, refused: refusalOf(holding, resource),
        ...(held === undefined && heldSiblings.length > 0 ? { held: heldSiblings } : {}),
      }
    })
    .sort((left, right) => left.label.localeCompare(right.label) || left.id.localeCompare(right.id))
}

/** Whether the user may change `row`: a node that holds the resource can always lose it, and one the hub manages can
 * gain it while the hub may lend it and the node never refused it. While `allNodes`, a library entry goes to every
 * node the hub manages, so none of those changes. */
export const changeable = (row: NodeRow, lendable: boolean, allNodes = false) =>
  !(allNodes && row.managed) && (row.holds || (row.managed && lendable && row.refused === undefined))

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

/** The rows `plan` gives the resource to in place of a sibling they hold. */
export const switchesOf = (plan: Plan) => plan.add.filter((row) => row.held !== undefined)

/** The changes one save sends for `plan`: the resource's own, then each sibling taken off the nodes switching from it,
 * which the hub applies with it at once. */
export function changesOf(resource: HubResource, plan: Plan): AssignmentChange[] {
  const own: AssignmentChange = { resource, add: plan.add.map((row) => ({ node: row.id })), remove: plan.remove.map((row) => ({ node: row.id })) }
  const switched = new Map<string, string[]>()
  for (const { id, held } of plan.add) for (const sibling of held ?? []) switched.set(sibling.id, [...(switched.get(sibling.id) ?? []), id])
  return [own, ...[...switched].map(([id, nodes]): AssignmentChange => ({ resource: { kind: "variable", id }, add: [], remove: nodes.map((node) => ({ node })) }))]
}

/** `changes` with the hub itself, as the holder `self`, given the resource of the first change or taken off it as `on`
 * says, or as they are when `on` is null. Only a library entry or a firewall profile has the hub as a holder. */
export function withSelf(changes: AssignmentChange[], on: boolean | null): AssignmentChange[] {
  const [own, ...rest] = changes
  if (on === null || own === undefined) return changes
  const self = { node: SELF_NODE }
  return [on ? { ...own, add: [...own.add, self] } : { ...own, remove: [...own.remove, self] }, ...rest]
}

/** Whether `result` answers for `resource` rather than for a sibling a switch took off. */
const answersFor = (result: NodeOutcome, resource: HubResource) => result.resource.kind !== "variable" || resource.kind !== "variable" || result.resource.id === resource.id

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

/** `earlier` with the outcome of each node `answered` names replaced by the new one, so a retry keeps the rest. */
function mergedOutcomes(earlier: readonly NodeOutcome[], answered: readonly NodeOutcome[]): NodeOutcome[] {
  const nodes = new Set(answered.map((result) => result.node))
  return [...earlier.filter((result) => !nodes.has(result.node)), ...answered]
}

/** The labels of the nodes whose hold on `resource` differs between two reads. */
export function movedBetween(before: AssignmentsReply, after: AssignmentsReply, resource: HubResource): string[] {
  const held = (reply: AssignmentsReply) => new Map(reply.nodes.map((holding) => [holding.node, heldBy(holding, resource) !== undefined]))
  const was = held(before)
  return after.nodes.filter((holding) => (was.get(holding.node) ?? false) !== (heldBy(holding, resource) !== undefined)).map((holding) => holding.label)
}

/** Which nodes may use `resource`, changed for many nodes in one save while `open`, and with `hub` whether this hub
 * uses it itself, saved first. Edits are kept as what the user changed, never as a whole list, so a save after a
 * conflict sends only what the refused save would have changed, against what holds now. A conflict reads again, names
 * what moved, and goes back to review. What a save did for this hub and for each node stays until a later save
 * answers for it, so neither a failed node write nor a retry loses the other. `onChanged` hears each save that changed
 * something. */
export function useManageNodes(resource: HubResource, open: boolean, onChanged?: () => void, hub?: HubSide, siblings: readonly Sibling[] = []) {
  const client = useApp((state) => state.hubProviderAccountsClient)
  const listed = useApp(listedNodes)
  const [reply, setReply] = useState<AssignmentsReply | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [edits, setEdits] = useState<ReadonlyMap<string, boolean>>(new Map())
  const [query, setQuery] = useState("")
  const [step, setStep] = useState<ManageStep>("targets")
  const [results, setResults] = useState<NodeOutcome[]>([])
  const [switched, setSwitched] = useState<NodeOutcome[]>([])
  const [submitted, setSubmitted] = useState<ReadonlyMap<string, boolean>>(new Map())
  const [saving, setSaving] = useState(false)
  const [saveFailure, setSaveFailure] = useState<string | null>(null)
  const [moved, setMoved] = useState<string[] | null>(null)
  const [hubMoved, setHubMoved] = useState(false)
  const [hubEdit, setHubEdit] = useState<boolean | null>(null)
  const [hubResult, setHubResult] = useState<HubOutcome | null>(null)
  const [hubSubmitted, setHubSubmitted] = useState<boolean | null>(null)
  const [sameNames, setSameNames] = useState<SameName[]>([])

  useEffect(() => {
    if (!open) return
    const cancel = new AbortController()
    setReply(null)
    setSameNames([])
    setFailure(null)
    setEdits(new Map())
    setQuery("")
    setStep("targets")
    setResults([])
    setSwitched([])
    setSaveFailure(null)
    setMoved(null)
    setHubMoved(false)
    setHubEdit(null)
    setHubResult(null)
    client.assignments(cancel.signal).then(
      (read) => { if (!cancel.signal.aborted) setReply(read) },
      (error: unknown) => { if (!cancel.signal.aborted) setFailure(messageOf(error)) },
    )
    return () => cancel.abort()
  }, [client, open])

  const online = useCallback((node: string) => listed.find((linked) => linked.id === node)?.online ?? false, [listed])
  const rows = reply === null ? [] : rowsOf(reply, resource, online, siblings)
  const plan = planOf(rows, edits)
  const chosen = (row: NodeRow) => edits.get(row.id) ?? row.holds
  const label = (node: string) => reply?.nodes.find((holding) => holding.node === node)?.label ?? shortNodeId(node)

  const choose = (row: NodeRow, on: boolean) => setEdits(edited(edits, row, on))
  /** Whether the hub's own row rides in the assignment change, as the holder `self`. */
  const inline = hub !== undefined && hub.set === undefined
  const selfHolds = (read: AssignmentsReply | null) => hubHolds(read, resource)
  const hubOn = hub !== undefined && (inline ? (selfHolds(reply) ?? hub.on) : hub.on)
  const hubChosen = hub !== undefined && (hubEdit ?? hubOn)
  /** What saving sets this hub's own use to, or null when it changes nothing there. */
  const hubChange = hub !== undefined && hubEdit !== null && hubEdit !== hubOn ? hubEdit : null
  const chooseHub = (on: boolean) => setHubEdit(hub === undefined || on === hubOn ? null : on)

  /** Chooses every changeable row matching the search, and this hub's, or none of them once all are chosen. */
  const chooseMatching = (lendable: boolean, allNodes = false) => {
    const shown = matching(rows, query).filter((row) => changeable(row, lendable, allNodes))
    const withHub = hub?.changeable === true
    const on = !(shown.every(chosen) && (!withHub || hubChosen))
    setEdits(shown.reduce((next, row) => edited(next, row, on), new Map(edits)))
    if (withHub) chooseHub(on)
  }

  /** Sets this hub's own use to `on`, answering what it did, or null once it changed since it was read, after reading
   * it again and going back to review with `delta` still to save. */
  const submitHub = async (on: boolean, delta: ReadonlyMap<string, boolean>): Promise<HubOutcome | null> => {
    if (hub?.set === undefined) return null
    const set = await hub.set(on)
    if (set.outcome === "done") return { on }
    if (set.outcome === "refused") return { on, refused: set.reason }
    await hub.reread?.()
    setHubMoved(true)
    setMoved([])
    setHubEdit(on)
    setEdits(delta)
    setStep("review")
    return null
  }

  const submit = async (wanted: ReadonlyMap<string, boolean>, wantedHub: boolean | null) => {
    if (reply === null) return
    const planned = planOf(rows, wanted)
    const delta = editsOf(planned)
    const inlineHub = inline ? wantedHub : null
    const changes = withSelf(changesOf(resource, planned), inlineHub)
    setSaving(true)
    setSaveFailure(null)
    setHubMoved(false)
    try {
      if (wantedHub !== null && !inline) {
        const hubDone = await submitHub(wantedHub, delta)
        if (hubDone === null) return
        setHubResult(hubDone)
        setHubEdit(null)
        setHubSubmitted(wantedHub)
        if (hubDone.refused === undefined) onChanged?.()
      }
      if (planned.add.length + planned.remove.length === 0 && inlineHub === null) {
        setEdits(new Map())
        setMoved(null)
        setStep("results")
        return
      }
      const answer = await client.changeAssignments(reply.revision, changes)
      setReply(answer)
      const answered = (answer.results ?? []).filter((result) => result.node !== SELF_NODE)
      const selfResult = answer.results?.find((result) => result.node === SELF_NODE)
      if (inlineHub !== null) {
        setHubResult({ on: inlineHub, ...(selfResult?.outcome === "refused" ? { refused: outcomeReason(selfResult) ?? OUTCOME_LABELS.refused } : {}) })
        setHubEdit(null)
        setHubSubmitted(inlineHub)
      }
      setSameNames(answer.same_name_on_node ?? [])
      setResults((earlier) => mergedOutcomes(earlier, answered.filter((result) => answersFor(result, resource))))
      setSwitched((earlier) => mergedOutcomes(earlier, answered.filter((result) => !answersFor(result, resource))))
      setSubmitted((earlier) => new Map([...earlier, ...delta]))
      setEdits(new Map())
      setMoved(null)
      setStep("results")
      onChanged?.()
    } catch (error) {
      if (error instanceof Refused && error.status === STALE_STATUS) {
        try {
          const fresh = await client.assignments()
          setMoved(movedBetween(reply, fresh, resource))
          if (inline) setHubMoved(selfHolds(reply) !== selfHolds(fresh))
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
  const hubFailed = hubResult?.refused !== undefined
  /** Sends again what the last save wanted for each node it refused, and for this hub when it refused that. */
  const retryFailed = () => submit(
    new Map(failed.flatMap((result) => (submitted.has(result.node) ? [[result.node, submitted.get(result.node) === true] as const] : []))),
    hubFailed ? hubSubmitted : null,
  )
  const changes = plan.add.length + plan.remove.length + (hubChange === null ? 0 : 1)

  return {
    reply, failure, rows, plan, changes, chosen, label, online, choose, chooseMatching, query, setQuery, step, setStep, save: () => submit(edits, hubChange), retryFailed, results, switched,
    failed, hubFailed, saving, saveFailure, moved, hubMoved, hubChosen, hubChange, chooseHub, hubResult, sameNames,
  }
}
