import { useState } from "react"
import { ServerIcon, Trash2Icon, XIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { bulkLabel, bulkSummary, CLEAR_SELECTION, SELECTED_PROFILES, type PowerOutcome } from "@/computers/bulk"
import { REMOVE, sourceOf, type FirewallProfile } from "@/computers/firewall"
import { BULK_DONE, BULK_REMOVE_DETAIL, hubRefusal, MOVE_DETAIL, MOVE_TO_HUB, moveRefusal, moveTitle, NOT_MOVABLE, onMachine, removeTitle, STILL_USED, type ProfileBulkAction } from "@/computers/hub-firewall"
import type { NodeId } from "@/lib/node"
import { machineLabel, useApp } from "@/store"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { BulkButton, BulkFoot, type BulkOutcome } from "./computer-selection"

/** A profile chosen on the Firewalls tab: its machine, and whether any computer there uses it. */
export interface ChosenProfile {
  key: string
  node: NodeId
  profile: FirewallProfile
  used: boolean
}

/** Moves the chosen profiles to the hub or deletes them, one at a time, then says how each went and leaves chosen only
 * those it did not do. */
export function ProfilesBulkBar({ chosen, grouped, clear, deselect }: { chosen: readonly ChosenProfile[]; grouped: boolean; clear: () => void; deselect: (keys: readonly string[]) => void }) {
  const hub = useApp((state) => state.hubFirewallApi)
  const refreshHub = useApp((state) => state.refreshHubFirewall)
  const refresh = useApp((state) => state.refreshFirewalls)
  const removeProfile = useApp((state) => state.removeFirewallProfile)
  const machines = useApp(useShallow((state) => Object.fromEntries(chosen.map((item) => [item.node, machineLabel(state, item.node) ?? item.node]))))
  const [busy, setBusy] = useState<ProfileBulkAction | null>(null)
  const [confirming, setConfirming] = useState<{ action: ProfileBulkAction; items: readonly ChosenProfile[] } | null>(null)
  const [outcomes, setOutcomes] = useState<{ action: ProfileBulkAction; items: BulkOutcome[] } | null>(null)

  const outcomeOf = async (action: ProfileBulkAction, { node, profile, used }: ChosenProfile): Promise<Pick<PowerOutcome, "outcome" | "reason">> => {
    if (action === "move") {
      if (sourceOf(profile).kind !== "local") return { outcome: "skipped", reason: NOT_MOVABLE }
      try {
        const refused = moveRefusal(await hub.importProfile(node, profile.id, profile.revision), machines[node] ?? node)
        return refused === null ? { outcome: "done", reason: null } : { outcome: "failed", reason: refused }
      } catch (refused) {
        return { outcome: "failed", reason: hubRefusal(refused).message }
      }
    }
    if (used) return { outcome: "skipped", reason: STILL_USED }
    const refused = await removeProfile(node, profile.id, profile.revision)
    return refused === null ? { outcome: "done", reason: null } : { outcome: "failed", reason: refused.error }
  }

  const run = async (action: ProfileBulkAction, items: readonly ChosenProfile[]) => {
    setBusy(action)
    setOutcomes(null)
    const done: BulkOutcome[] = []
    for (const item of items) {
      const { outcome, reason } = await outcomeOf(action, item)
      done.push({ key: item.key, name: onMachine(item.profile.name, grouped ? (machines[item.node] ?? null) : null), outcome, label: bulkLabel(BULK_DONE[action], outcome), reason })
    }
    await Promise.all([...(action === "move" ? [refreshHub()] : []), ...[...new Set(items.map((item) => item.node))].map(refresh)])
    deselect(done.filter((item) => item.outcome === "done").map((item) => item.key))
    setBusy(null)
    setOutcomes({ action, items: done })
  }

  if (chosen.length === 0 && outcomes === null && busy === null) return null
  return (
    <>
      <BulkFoot
        label={SELECTED_PROFILES}
        count={chosen.length}
        outcomes={outcomes && { summary: bulkSummary(BULK_DONE[outcomes.action], outcomes.items), items: outcomes.items }}
        dismiss={() => setOutcomes(null)}
        testId="profiles-bulk"
      >
        <BulkButton label={MOVE_TO_HUB} icon={ServerIcon} onClick={() => setConfirming({ action: "move", items: chosen })} disabled={busy !== null} busy={busy === "move"} testId="profiles-bulk-move" />
        <BulkButton label={REMOVE} icon={Trash2Icon} onClick={() => setConfirming({ action: "remove", items: chosen })} disabled={busy !== null} busy={busy === "remove"} testId="profiles-bulk-remove" />
        <BulkButton label={CLEAR_SELECTION} icon={XIcon} onClick={clear} disabled={busy !== null} testId="profiles-bulk-clear" />
      </BulkFoot>
      <ConfirmAction
        open={confirming !== null}
        onOpenChange={(open) => { if (!open) setConfirming(null) }}
        title={confirming?.action === "move" ? moveTitle(confirming.items.length) : removeTitle(confirming?.items.length ?? 0)}
        detail={confirming?.action === "move" ? MOVE_DETAIL : BULK_REMOVE_DETAIL}
        confirm={confirming?.action === "move" ? MOVE_TO_HUB : REMOVE}
        destructive={confirming?.action !== "move"}
        onConfirm={() => {
          if (confirming) void run(confirming.action, confirming.items)
          setConfirming(null)
        }}
        testId="profiles-bulk-confirm"
      />
    </>
  )
}
