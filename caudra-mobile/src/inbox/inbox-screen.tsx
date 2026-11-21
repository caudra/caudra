import { useEffect, useState, type ReactNode } from "react"
import { router, useIsFocused } from "expo-router"
import { Pressable, Switch, Text, TextInput, View } from "react-native"

import type { CommissionAction, CommissionView, Decision, HeldReview, InboxItem, PausedWork, WorkAction } from "@/inbox/api"
import {
  awaitsApproval,
  cancellable,
  COMMISSION_DECIDED,
  COMMISSION_DISMISSED,
  EMPTY_INBOX,
  guidable,
  HELD_DECIDED,
  itemKey,
  latestNote,
  MESSAGING_OFF,
  NO_COMMISSIONS,
  parties,
  recipient,
  sections,
  senderName,
  STATE_LABELS,
  watchable,
  why,
  WORK_REVIEWED,
} from "@/inbox/model"
import { failureText, useApp } from "@/store"
import { WATCH } from "@/watch/presentation"
import { watchHref } from "~/navigation/routes"
import { useForeground } from "~/terminal/use-foreground"
import { SectionScroll } from "~/ui/section-scroll"

export const READING_INBOX = "Reading the inbox…"
export const GUIDANCE_SENT = "Guidance sent."
const REASON_PLACEHOLDER = "Why (its requester reads this)"
const GUIDE_PLACEHOLDER = "Guidance for the assignee"
const INTERRUPT = "Interrupt its current step"
const COMMISSIONS = "Commissions"
const SHOW_COMMISSIONS = "Show every commission"

type Asking = { action: Exclude<CommissionAction, "approve">; reason: string } | null

function Action({ label, testID, onPress, disabled = false, primary = false }: { label: string; testID: string; onPress: () => void; disabled?: boolean; primary?: boolean }) {
  return (
    <Pressable testID={testID} accessibilityRole="button" disabled={disabled} onPress={onPress} className={`min-h-11 justify-center rounded-md px-4 disabled:opacity-50 ${primary ? "bg-primary" : "border border-border"}`}>
      <Text className={primary ? "text-primary-foreground" : "text-foreground"}>{label}</Text>
    </Pressable>
  )
}

/** One commission: who asked whom and what, where it stands, and what the owner may do with it here. */
export function CommissionRow({ commission, busy, run, dismissible = false, renderDetails }: { commission: CommissionView; busy: boolean; run: (work: () => Promise<string>) => void; dismissible?: boolean; renderDetails?: (body: ReactNode, actions: ReactNode) => ReactNode }) {
  const decideCommission = useApp((state) => state.decideCommission)
  const dismissCommission = useApp((state) => state.dismissCommission)
  const guideCommission = useApp((state) => state.guideCommission)
  const [asking, setAsking] = useState<Asking>(null)
  const [guidance, setGuidance] = useState("")
  const [interrupt, setInterrupt] = useState(false)
  const note = latestNote(commission)
  const decide = (action: CommissionAction, reason?: string) =>
    run(async () => {
      await decideCommission(commission, action, reason)
      setAsking(null)
      return COMMISSION_DECIDED[action]
    })
  const dismiss = () =>
    run(async () => {
      await dismissCommission(commission)
      return COMMISSION_DISMISSED
    })
  const guide = () =>
    run(async () => {
      await guideCommission(commission, { text: guidance.trim(), interrupt })
      setGuidance("")
      setInterrupt(false)
      return GUIDANCE_SENT
    })
  const canWatch = !renderDetails && watchable(commission)
  const canDecide = awaitsApproval(commission)
  const canCancel = cancellable(commission)
  const actions = canWatch || canDecide || canCancel || dismissible ? (
    <>
      <View className="flex-row flex-wrap gap-2">
        {canWatch && <Action testID="watch-commission" label={WATCH} onPress={() => router.push(watchHref(commission.id))} />}
        {canDecide && <Action testID="approve-commission" label="Approve" primary disabled={busy} onPress={() => decide("approve")} />}
        {canDecide && <Action testID="reject-commission" label="Reject" disabled={busy} onPress={() => setAsking({ action: "reject", reason: "" })} />}
        {canCancel && <Action testID="cancel-commission" label="Cancel" disabled={busy} onPress={() => setAsking({ action: "cancel", reason: "" })} />}
        {dismissible && <Action testID="dismiss-commission" label="Dismiss" disabled={busy} onPress={dismiss} />}
      </View>
      {asking && (asking.action === "reject" ? canDecide : canCancel) && (
        <View className="gap-2">
          <TextInput testID="commission-reason" placeholder={REASON_PLACEHOLDER} value={asking.reason} onChangeText={(reason) => setAsking({ ...asking, reason })} className="min-h-11 rounded-md border border-border px-3 text-foreground" />
          <Action testID="confirm-commission" label={asking.action === "reject" ? "Reject" : "Cancel commission"} disabled={busy || asking.reason.trim() === ""} onPress={() => decide(asking.action, asking.reason.trim())} />
        </View>
      )}
    </>
  ) : null
  const body = (
    <View testID={`commission-${commission.id}`} className="gap-2 rounded-lg border border-border p-3">
      <Text className="font-semibold text-foreground">{parties(commission)}</Text>
      <Text className="text-sm text-muted-foreground">{STATE_LABELS[commission.state]}</Text>
      {commission.text && <Text numberOfLines={renderDetails ? undefined : 3} className="text-foreground">{commission.text}</Text>}
      {note && <Text className="text-sm text-muted-foreground">{note}</Text>}
      {!renderDetails && actions}
      {guidable(commission) && (
        <View className="gap-2">
          <TextInput testID="guide-text" placeholder={GUIDE_PLACEHOLDER} multiline value={guidance} onChangeText={setGuidance} className="min-h-16 rounded-md border border-border px-3 text-foreground" />
          <View className="flex-row items-center justify-between gap-4">
            <Text className="flex-1 text-foreground">{INTERRUPT}</Text>
            <Switch testID="guide-interrupt" accessibilityLabel={INTERRUPT} value={interrupt} onValueChange={setInterrupt} />
          </View>
          <Action testID="send-guidance" label="Send guidance" disabled={busy || guidance.trim() === ""} onPress={guide} />
        </View>
      )}
    </View>
  )
  return renderDetails ? renderDetails(body, actions) : body
}

/** A message held for review: its text once read, then the owner's decision. */
function HeldRow({ item, row, busy, run }: { item: InboxItem; row: number; busy: boolean; run: (work: () => Promise<string>) => void }) {
  const reviewHeld = useApp((state) => state.reviewHeld)
  const decideHeld = useApp((state) => state.decideHeld)
  const [review, setReview] = useState<HeldReview | null>(null)
  const read = () =>
    run(async () => {
      setReview(await reviewHeld(row))
      return ""
    })
  const decide = (held: HeldReview, decision: Decision) =>
    run(async () => {
      await decideHeld(row, held, decision)
      return HELD_DECIDED[decision]
    })
  return (
    <View className="gap-2">
      {review === null ? (
        <Action testID="review-held" label="Review" disabled={busy} onPress={read} />
      ) : (
        <>
          <Text testID="held-text" className="rounded-md border border-border p-2 text-foreground">{review.text}</Text>
          <View className="flex-row flex-wrap gap-2">
            <Action testID="approve-held" label="Release" primary disabled={busy} onPress={() => decide(review, "approve")} />
            <Action testID="reject-held" label="Reject" disabled={busy} onPress={() => decide(review, "reject")} />
          </View>
        </>
      )}
      {item.sender && <Text className="text-xs text-muted-foreground">From {senderName(item.sender)}</Text>}
    </View>
  )
}

function ItemRow({ item, busy, run }: { item: InboxItem; busy: boolean; run: (work: () => Promise<string>) => void }) {
  const reviewWork = useApp((state) => state.reviewWork)
  const reason = why(item)
  const work = item.work
  const review = (paused: PausedWork, action: WorkAction) =>
    run(async () => {
      await reviewWork(paused, action)
      return WORK_REVIEWED[action]
    })
  return (
    <View testID={`inbox-${itemKey(item)}`} className="gap-2 rounded-lg border border-border p-3">
      <Text className="font-semibold text-foreground">{recipient(item)}</Text>
      {item.sender && item.kind !== "held" && <Text numberOfLines={3} className="text-foreground">{item.sender.text}</Text>}
      {reason && <Text className="text-sm text-muted-foreground">{reason}</Text>}
      {item.kind === "held" && item.row !== null && <HeldRow item={item} row={item.row} busy={busy} run={run} />}
      {work && (
        <View className="flex-row flex-wrap gap-2">
          <Action testID="retry-work" label="Retry" primary disabled={busy} onPress={() => review(work, "retry")} />
          <Action testID="cancel-work" label="Cancel" disabled={busy} onPress={() => review(work, "cancel")} />
        </View>
      )}
    </View>
  )
}

/** The hub's inbox on the phone: what waits on its owner, read as it opens and again as the hub says it changed. */
export function Inbox() {
  const listing = useApp((state) => state.inboxListing)
  const error = useApp((state) => state.inboxError)
  const refreshInbox = useApp((state) => state.refreshInbox)
  const followInbox = useApp((state) => state.followInbox)
  const moreInbox = useApp((state) => state.moreInbox)
  const commissions = useApp((state) => state.commissionListing)
  const refreshCommissions = useApp((state) => state.refreshCommissions)
  const moreCommissions = useApp((state) => state.moreCommissions)
  const refresh = useApp((state) => state.refresh)
  const [busy, setBusy] = useState(false)
  const [said, setSaid] = useState<{ text: string; failed: boolean } | null>(null)
  const focused = useIsFocused()
  const foreground = useForeground()
  const shown = focused && foreground
  useEffect(() => {
    if (!shown) return
    void refreshInbox()
    return followInbox()
  }, [shown, followInbox, refreshInbox])
  const run = (work: () => Promise<string>) => {
    setBusy(true)
    setSaid(null)
    work()
      .then(
        (text) => setSaid(text ? { text, failed: false } : null),
        (cause: unknown) => {
          const text = failureText(cause, refresh)
          setSaid(text === null ? null : { text, failed: true })
        }
      )
      .finally(() => setBusy(false))
  }
  const groups = listing?.kind === "listed" ? sections(listing.items, listing.more) : []
  const more = listing?.kind === "listed" && listing.next !== null && <Action testID="inbox-more" label="Show more" onPress={() => void moreInbox()} />
  return (
    <SectionScroll sections={listing?.kind !== "listed" ? [] : [
      ...groups.map((section, index) => ({ key: section.kind, title: section.title, body: <>
        {section.items.map((item) =>
          item.commission ? <CommissionRow key={itemKey(item)} commission={item.commission} busy={busy} run={run} dismissible={item.kind === "commission_failed"} /> : <ItemRow key={itemKey(item)} item={item} busy={busy} run={run} />
        )}
        {section.unlisted && <Text testID={`inbox-unlisted-${section.kind}`} className="text-sm text-muted-foreground">{section.unlisted}</Text>}
        {index === groups.length - 1 && more}
      </> })),
      { key: "commissions", title: COMMISSIONS, body: <>
        {commissions === null && <Action testID="show-commissions" label={SHOW_COMMISSIONS} onPress={() => void refreshCommissions()} />}
        {commissions?.items.length === 0 && <Text className="text-muted-foreground">{NO_COMMISSIONS}</Text>}
        {commissions?.items.map((commission) => <CommissionRow key={commission.id} commission={commission} busy={busy} run={run} />)}
        {commissions?.next != null && <Action testID="commissions-more" label="Show more" onPress={() => void moreCommissions()} />}
      </> },
    ]}>
      {error && <Text accessibilityRole="alert" className="text-destructive">{error}</Text>}
      {said && <Text testID="inbox-said" accessibilityRole={said.failed ? "alert" : undefined} className={said.failed ? "text-destructive" : "text-foreground"}>{said.text}</Text>}
      {listing === null && !error && <Text className="text-muted-foreground">{READING_INBOX}</Text>}
      {listing?.kind === "off" && <Text className="text-muted-foreground">{MESSAGING_OFF}</Text>}
      {listing?.kind === "listed" && listing.items.length === 0 && <Text className="text-muted-foreground">{EMPTY_INBOX}</Text>}
      {!groups.length && more}
    </SectionScroll>
  )
}
