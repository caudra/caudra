import { useState } from "react"
import { router } from "expo-router"
import { Text, TextInput, View } from "react-native"

import type { CommissionAction, CommissionState, CommissionView } from "@/inbox/api"
import { awaitsApproval, cancellable, COMMISSION_DECIDED, COMMISSION_DISMISSED, guidable, latestNote, parties, STATE_LABELS, watchable } from "@/inbox/model"
import type { PillTone } from "@/lib/state-tone"
import type { Said } from "@/headless/use-control"
import { useApp } from "@/store"
import { WATCH } from "@/watch/presentation"
import { BottomSheet, Buttons, SaidLine, SheetTitle } from "~/asks/controls"
import { watchHref } from "~/navigation/routes"
import { Button } from "~/ui/button"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { StatusPill } from "~/ui/status-pill"
import { Switch } from "~/ui/switch"

export const GUIDANCE_SENT = "Guidance sent."
export const NEEDS_APPROVAL = "Needs approval"
export const COMMISSION_DETAILS = "Commission details"
export const REVIEW = "Review"
const REASON_PLACEHOLDER = "Why (its requester reads this)"
const GUIDE_PLACEHOLDER = "Guidance for the assignee"
const INTERRUPT = "Interrupt its current step"
const COMMISSION_TONES: Record<CommissionState, PillTone> = {
  requested: "muted",
  accepted: "busy",
  in_progress: "busy",
  completed: "ok",
  failed: "error",
  declined: "error",
  cancelled: "muted",
}

export type Run = (work: () => Promise<string>) => void
type Asking = { action: Exclude<CommissionAction, "approve">; reason: string } | null

export function CommissionPill({ commission }: { commission: CommissionView }) {
  return awaitsApproval(commission)
    ? <StatusPill label={NEEDS_APPROVAL} tone="warn" />
    : <StatusPill label={STATE_LABELS[commission.state]} tone={COMMISSION_TONES[commission.state]} live={commission.state === "in_progress"} />
}

/** All of a commission and what its owner may do with it: approve it, or
 * reject or cancel it with a reason its requester reads, and guide its
 * assignee while it works. */
export function CommissionSheet({ commission, testID, busy, run, said, onClose }: { commission: CommissionView; testID: string; busy: boolean; run: Run; said: Said; onClose: () => void }) {
  const decideCommission = useApp((state) => state.decideCommission)
  const guideCommission = useApp((state) => state.guideCommission)
  const [asking, setAsking] = useState<Asking>(null)
  const [guidance, setGuidance] = useState("")
  const [interrupt, setInterrupt] = useState(false)
  const note = latestNote(commission)
  const canDecide = awaitsApproval(commission)
  const canCancel = cancellable(commission)
  const decide = (action: CommissionAction, reason?: string) =>
    run(async () => {
      await decideCommission(commission, action, reason)
      setAsking(null)
      return COMMISSION_DECIDED[action]
    })
  const guide = () =>
    run(async () => {
      await guideCommission(commission, { text: guidance.trim(), interrupt })
      setGuidance("")
      setInterrupt(false)
      return GUIDANCE_SENT
    })
  const footer = (canDecide || canCancel) && <>
    <Buttons>
      {canDecide && <Button testID="approve-commission" tone="primary" icon={icons.approve} label="Approve" disabled={busy} onPress={() => decide("approve")} />}
      {canDecide && <Button testID="reject-commission" tone="outline" icon={icons.deny} label="Reject" disabled={busy} onPress={() => setAsking({ action: "reject", reason: "" })} />}
      {canCancel && <Button testID="cancel-commission" tone="outline" icon={icons.stop} label="Cancel" disabled={busy} onPress={() => setAsking({ action: "cancel", reason: "" })} />}
    </Buttons>
    {asking && (asking.action === "reject" ? canDecide : canCancel) && (
      <View className="gap-2">
        <TextInput testID="commission-reason" placeholder={REASON_PLACEHOLDER} value={asking.reason} onChangeText={(reason) => setAsking({ ...asking, reason })}
          placeholderTextColorClassName="accent-muted-foreground" className="min-h-11 rounded-md border border-border px-3 text-foreground" />
        <Button testID="confirm-commission" tone="destructive" label={asking.action === "reject" ? "Reject" : "Cancel commission"} disabled={busy || asking.reason.trim() === ""} onPress={() => decide(asking.action, asking.reason.trim())} />
      </View>
    )}
  </>
  return (
    <BottomSheet testID={testID} visible onClose={onClose} header={<SheetTitle>{COMMISSION_DETAILS}</SheetTitle>} footer={footer}>
      <Text className="font-semibold text-foreground">{parties(commission)}</Text>
      <CommissionPill commission={commission} />
      {commission.text && <Text selectable className="text-foreground">{commission.text}</Text>}
      {note && <Text selectable className="text-sm text-muted-foreground">{note}</Text>}
      {guidable(commission) && (
        <View className="gap-2">
          <TextInput testID="guide-text" placeholder={GUIDE_PLACEHOLDER} multiline value={guidance} onChangeText={setGuidance}
            placeholderTextColorClassName="accent-muted-foreground" className="min-h-16 rounded-md border border-border px-3 text-foreground" />
          <View className="min-h-11 flex-row items-center justify-between gap-4">
            <Text className="flex-1 text-foreground">{INTERRUPT}</Text>
            <Switch testID="guide-interrupt" accessibilityLabel={INTERRUPT} value={interrupt} onValueChange={setInterrupt} />
          </View>
          <Button testID="send-guidance" tone="outline" icon={icons.guide} label="Send guidance" disabled={busy || guidance.trim() === ""} onPress={guide} />
        </View>
      )}
      <SaidLine said={said} />
    </BottomSheet>
  )
}

/** One commission in the inbox: who asked whom, where it stands, and what it
 * asks, with Review while it awaits approval and Watch once it runs. The rest
 * waits in its details. */
export function CommissionRow({ commission, busy, run, said, dismissible = false }: { commission: CommissionView; busy: boolean; run: Run; said: Said; dismissible?: boolean }) {
  const dismissCommission = useApp((state) => state.dismissCommission)
  const [open, setOpen] = useState(false)
  const note = latestNote(commission)
  const awaiting = awaitsApproval(commission)
  const canWatch = watchable(commission)
  const dismiss = () =>
    run(async () => {
      await dismissCommission(commission)
      return COMMISSION_DISMISSED
    })
  return (
    <View testID={`commission-${commission.id}`} className="gap-2 rounded-lg border border-border py-2 pl-3 pr-1">
      <View className="flex-row items-center gap-2">
        <View className="min-w-0 flex-1 gap-1">
          <Text numberOfLines={1} className="font-semibold text-foreground">{parties(commission)}</Text>
          <CommissionPill commission={commission} />
        </View>
        <IconButton testID="commission-more" icon={icons.more} label={COMMISSION_DETAILS} onPress={() => setOpen(true)} />
      </View>
      {commission.text && <Text numberOfLines={1} className="pr-2 text-foreground">{commission.text}</Text>}
      {note && <Text numberOfLines={1} className="pr-2 text-sm text-muted-foreground">{note}</Text>}
      {(awaiting || canWatch || dismissible) && (
        <Buttons>
          {awaiting && <Button testID="review-commission" tone="primary" icon={icons.permission} label={REVIEW} onPress={() => setOpen(true)} />}
          {canWatch && <Button testID="watch-commission" tone="outline" icon={icons.watch} label={WATCH} onPress={() => router.push(watchHref(commission.id))} />}
          {dismissible && <Button testID="dismiss-commission" tone="outline" icon={icons.close} label="Dismiss" disabled={busy} onPress={dismiss} />}
        </Buttons>
      )}
      {open && <CommissionSheet testID="commission-details" commission={commission} busy={busy} run={run} said={said} onClose={() => setOpen(false)} />}
    </View>
  )
}
