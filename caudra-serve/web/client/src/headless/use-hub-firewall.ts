import { useCallback, useEffect, useState } from "react"

import type { FirewallPolicy, FirewallProfile } from "@/computers/firewall"
import { holderStatus, hubRefusal, leavingHub, listedProfile, STALE_HUB_PROFILES, STALE_MACHINES, THIS_HUB, type HubFirewallListing, type HubProfileChange } from "@/computers/hub-firewall"
import { changesOf, hubHolds, planOf, rowsOf, type NodeRow } from "@/headless/use-hub-assignments"
import type { AssignmentsReply, HubResource, NodeOutcome } from "@/hub-provider-accounts/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { listedNodes, useApp, type HubFirewall } from "@/store"

/** How often the page reads the hub's profiles again while a machine is still applying one. */
const UPDATING_POLL_MS = 2_000

const updating = (listing: HubFirewallListing | null) =>
  listing?.profiles.some(({ profile, holders }) => holders.some((holder) => holderStatus(holder, profile) === "updating")) ?? false

/** The hub's firewall profiles, read while `watching` and again every few seconds while a machine is applying one. */
export function useHubFirewall(watching: boolean): HubFirewall {
  const refresh = useApp((state) => state.refreshHubFirewall)
  const hub = useApp((state) => state.hubFirewall)
  const polling = watching && updating(hub.listing)
  useEffect(() => {
    if (watching) void refresh()
  }, [refresh, watching])
  useEffect(() => {
    if (!polling) return
    const timer = setInterval(() => void refresh(), UPDATING_POLL_MS)
    return () => clearInterval(timer)
  }, [refresh, polling])
  return hub
}

/** Reads `node`'s profiles again every few seconds while it holds a copy this hub withdrew or deleted, until the machine
 * shows it detached. */
export function useHubCopiesSettling(node: NodeId, profiles: readonly FirewallProfile[]) {
  const refresh = useApp((state) => state.refreshFirewalls)
  const leaving = useApp((state) => profiles.some((profile) => leavingHub(state.hubFirewall.listing, state.info?.node_id ?? null, node, profile)))
  useEffect(() => {
    if (!leaving) return
    const timer = setInterval(() => void refresh(node), UPDATING_POLL_MS)
    return () => clearInterval(timer)
  }, [refresh, node, leaving])
}

/** What a save of a hub profile sends: the profile, then which machines get it. */
export interface HubProfileDraft {
  name: string
  policy: FirewallPolicy
  /** Whether the rules differ from the profile as read. */
  policyChanged: boolean
}

/** This hub's row and each paired node's for hub profile `id`, `null` for one not made yet. The hub comes first. */
export function machineRows(reply: AssignmentsReply, id: string | null, online: (node: string) => boolean): NodeRow[] {
  const resource: HubResource = { kind: "firewall_profile", id: id ?? "" }
  const self: NodeRow = { id: SELF_NODE, label: THIS_HUB, online: true, managed: true, holds: id !== null && (hubHolds(reply, resource) ?? false), keyless: false }
  return [self, ...rowsOf(reply, resource, online).filter((row) => row.managed || row.holds)]
}

/** Makes hub profile `id`, `null` for a new one, or changes it, with the machines that get it, while `open`. A save
 * changes the profile against the listing the page read, then the machines against the assignments read here, each
 * refused when it moved on meanwhile, which reads both again and says so. */
export function useHubProfileEditor(id: string | null, open: boolean) {
  const api = useApp((state) => state.hubFirewallApi)
  const client = useApp((state) => state.hubProviderAccountsClient)
  const refreshHub = useApp((state) => state.refreshHubFirewall)
  const listing = useApp((state) => state.hubFirewall.listing)
  const listed = useApp(listedNodes)
  const [profileId, setProfileId] = useState(id)
  const [assignments, setAssignments] = useState<AssignmentsReply | null>(null)
  const [edits, setEdits] = useState<ReadonlyMap<string, boolean>>(new Map())
  const [allNodes, setAllNodes] = useState<boolean | null>(null)
  const [saving, setSaving] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const [stale, setStale] = useState<string | null>(null)
  const [results, setResults] = useState<NodeOutcome[] | null>(null)

  const readAssignments = useCallback(async (signal?: AbortSignal) => {
    try {
      const read = await client.assignments(signal)
      if (!signal?.aborted) setAssignments(read)
    } catch (error) {
      if (!signal?.aborted) setFailure(hubRefusal(error).message)
    }
  }, [client])

  useEffect(() => {
    if (!open) return
    const cancel = new AbortController()
    void readAssignments(cancel.signal)
    return () => cancel.abort()
  }, [open, readAssignments])

  const listedNow = profileId === null ? undefined : listedProfile(listing, profileId)
  const online = (node: string) => listed.find((linked) => linked.id === node)?.online ?? false
  const rows = assignments === null ? [] : machineRows(assignments, profileId, online)
  const allChosen = allNodes ?? listedNow?.profile.all_nodes ?? false
  const chosen = (row: NodeRow) => (allChosen && row.managed) || (edits.get(row.id) ?? row.holds)
  const choose = (row: NodeRow, on: boolean) => {
    const next = new Map(edits)
    if (on === row.holds) next.delete(row.id)
    else next.set(row.id, on)
    setEdits(next)
  }
  const chooseAll = (on: boolean) => setAllNodes(on === (listedNow?.profile.all_nodes ?? false) ? null : on)
  const planned = planOf(rows, edits)
  /** While the profile goes to all machines, every managed one gets it without being named. */
  const plan = allChosen ? { add: planned.add.filter((row) => !row.managed), remove: planned.remove } : planned
  const machinesChanged = plan.add.length + plan.remove.length > 0 || allNodes !== null

  const save = async (draft: HubProfileDraft) => {
    if (assignments === null || listing === null) return
    setSaving(true)
    setFailure(null)
    setStale(null)
    let phase: "profile" | "machines" = "profile"
    try {
      let saved = profileId
      if (saved === null) {
        saved = (await api.create({ name: draft.name, policy: draft.policy, all_nodes: allChosen })).profile.id
        setProfileId(saved)
      } else if (listedNow !== undefined) {
        const change: HubProfileChange = {
          ...(draft.name !== listedNow.profile.name ? { name: draft.name } : {}),
          ...(draft.policyChanged ? { policy: draft.policy } : {}),
          ...(allNodes !== null ? { all_nodes: allNodes } : {}),
        }
        if (Object.keys(change).length > 0) await api.update(listing.revision, saved, change)
      }
      setAllNodes(null)
      phase = "machines"
      if (plan.add.length + plan.remove.length > 0) {
        const answer = await client.changeAssignments(assignments.revision, changesOf({ kind: "firewall_profile", id: saved }, plan))
        setAssignments(answer)
        setResults(answer.results ?? [])
      } else {
        setResults([])
      }
      setEdits(new Map())
    } catch (error) {
      const refusal = hubRefusal(error)
      if (refusal.stale) setStale(phase === "profile" ? STALE_HUB_PROFILES : STALE_MACHINES)
      else setFailure(refusal.message)
      await readAssignments()
    } finally {
      await refreshHub()
      setSaving(false)
    }
  }

  return { profileId, listed: listedNow, assignments, rows, chosen, choose, allChosen, chooseAll, plan, machinesChanged, save, saving, failure, stale, results, clearResults: () => setResults(null) }
}

export type HubProfileEditor = ReturnType<typeof useHubProfileEditor>
