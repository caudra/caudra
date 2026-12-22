import { useCallback, useEffect, useState } from "react"
import { useShallow } from "zustand/react/shallow"

import type { FirewallPolicy } from "@/computers/firewall"
import { holderStatus, hubRefusal, listedProfile, STALE_HUB_PROFILES, STALE_MACHINES, THIS_HUB, type HubFirewallListing, type HubProfile, type HubProfileChange } from "@/computers/hub-firewall"
import { changesOf, hubHolds, planOf, rowsOf, type NodeRow } from "@/headless/use-hub-assignments"
import type { AssignmentsReply, HubResource, NodeOutcome } from "@/hub-provider-accounts/api"
import { SELF_NODE } from "@/lib/node"
import { listedNodes, useApp, type HubFirewall } from "@/store"

/** How often the page reads the hub's profiles again while a machine is still applying one. */
export const UPDATING_POLL_MS = 2_000
/** How often while a machine that failed tries again on its own, twice per `RETRY_FAILED` in
 * `caudra-serve/src/link/firewall_sync.rs`. */
export const RETRYING_POLL_MS = 30_000
/** The longest wait between reads while the hub fails to answer. */
export const MAX_POLL_MS = 60_000

/** How long to wait before reading `listing` again: soon while a machine applies a profile, slower while one that failed
 * retries, longer after each of `failures` reads in a row that failed, and `null` while nothing is on its way. */
export function pollDelay(listing: HubFirewallListing | null, failures: number): number | null {
  const holders = listing?.profiles.flatMap(({ profile, holders }) => holders.map((holder) => ({ status: holderStatus(holder, profile), retrying: holder.retrying ?? false }))) ?? []
  const base = holders.some(({ status }) => status === "updating") ? UPDATING_POLL_MS : holders.some(({ status, retrying }) => status === "failed" && retrying) ? RETRYING_POLL_MS : null
  return base === null ? null : Math.min(base * 2 ** failures, MAX_POLL_MS)
}

/** The hub's profiles, read while `watching`, again when a machine comes online, and on a timer while a machine is
 * applying one or retrying one that failed. */
export function useHubFirewall(watching: boolean): HubFirewall {
  const refresh = useApp((state) => state.refreshHubFirewall)
  const hub = useApp((state) => state.hubFirewall)
  const online = useApp(useShallow((state) => listedNodes(state).filter((node) => node.online).map((node) => node.id)))
  const [failed, setFailed] = useState({ read: hub, count: 0 })
  if (failed.read !== hub) setFailed({ read: hub, count: hub.error === null ? 0 : failed.count + 1 })
  const delay = watching ? pollDelay(hub.listing, failed.count) : null
  useEffect(() => {
    if (watching) void refresh()
  }, [refresh, watching, online])
  useEffect(() => {
    if (delay === null) return
    const timer = setTimeout(() => void refresh(), delay)
    return () => clearTimeout(timer)
  }, [refresh, delay, hub])
  return hub
}

/** What a save of a hub profile sends: the profile, then which machines get it. */
export interface HubProfileDraft {
  name: string
  policy: FirewallPolicy
  /** Whether the rules differ from the profile as read. */
  policyChanged: boolean
  /** The computers of each machine, by node, the access review showed, sent with a change of rules or a review again. */
  reviewed: Record<string, string[]> | null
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
  /** The revision of the hub's profiles the person reviewed, which a save changes them at. */
  const [revision, setRevision] = useState(listing?.revision ?? null)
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

  /** Takes the hub's profiles as listed now as the ones the person reviewed. */
  const review = () => {
    setRevision(listing?.revision ?? null)
    setStale(null)
  }

  /** Saves `draft` against the profile as `base` had it, answering the profile as saved, `null` when the save failed. */
  const save = async (draft: HubProfileDraft, base: HubProfile | undefined): Promise<HubProfile | null> => {
    if (assignments === null || revision === null) return null
    setSaving(true)
    setFailure(null)
    setStale(null)
    let phase: "profile" | "machines" = "profile"
    let savedProfile = base ?? null
    try {
      if (profileId === null) {
        const created = await api.create({ name: draft.name, policy: draft.policy, all_nodes: allChosen })
        savedProfile = created.profile
        setProfileId(created.profile.id)
        setRevision(created.revision)
      } else if (base !== undefined) {
        const change: HubProfileChange = {
          ...(draft.name !== base.name ? { name: draft.name } : {}),
          ...(draft.policyChanged ? { policy: draft.policy } : {}),
          ...(allNodes !== null ? { all_nodes: allNodes } : {}),
          ...(draft.reviewed !== null ? { reviewed: draft.reviewed } : {}),
        }
        if (Object.keys(change).length > 0) {
          const updated = await api.update(revision, base.id, change)
          savedProfile = updated.profile
          setRevision(updated.revision)
        }
      }
      const saved = savedProfile?.id
      if (saved === undefined) return null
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
      return savedProfile
    } catch (error) {
      const refusal = hubRefusal(error)
      if (refusal.stale) setStale(phase === "profile" ? STALE_HUB_PROFILES : STALE_MACHINES)
      else setFailure(refusal.message)
      await readAssignments()
      return phase === "machines" ? savedProfile : null
    } finally {
      await refreshHub()
      setSaving(false)
    }
  }

  const retryAssignments = () => {
    setFailure(null)
    void readAssignments()
  }

  return { profileId, listed: listedNow, assignments, retryAssignments, rows, chosen, choose, allChosen, allNodes, chooseAll, plan, machinesChanged, save, review, saving, failure, stale, results, clearResults: () => setResults(null) }
}

export type HubProfileEditor = ReturnType<typeof useHubProfileEditor>
