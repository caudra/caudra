import { useEffect, useState } from "react"
import { useIsFocused } from "expo-router"
import { ActivityIndicator, Text, View } from "react-native"

import type { Decision, HeldReview, InboxItem, PausedWork, WorkAction } from "@/inbox/api"
import { EMPTY_INBOX, HELD_DECIDED, itemKey, MESSAGING_UNAVAILABLE, NO_COMMISSIONS, recipient, sections, senderName, why, WORK_REVIEWED } from "@/inbox/model"
import type { Said } from "@/headless/use-control"
import { failureText, useApp } from "@/store"
import { Buttons } from "~/asks/controls"
import { CommissionRow, REVIEW, type Run } from "~/inbox/commission-row"
import { useForeground } from "~/terminal/use-foreground"
import { Button } from "~/ui/button"
import { EmptyState } from "~/ui/empty-state"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"
import { SectionScroll } from "~/ui/section-scroll"

export const READING_INBOX = "Reading the inbox…"
const COMMISSIONS = "Commissions"
const SHOW_COMMISSIONS = "Show every commission"
const SHOW_MORE = "Show more"

/** A message held for review: its text once read, then the owner's decision. */
function HeldRow({ item, row, busy, run }: { item: InboxItem; row: number; busy: boolean; run: Run }) {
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
        <Button testID="review-held" tone="outline" icon={icons.permission} label={REVIEW} disabled={busy} onPress={read} />
      ) : (
        <>
          <Text testID="held-text" className="rounded-md border border-border p-2 text-foreground">{review.text}</Text>
          <Buttons>
            <Button testID="approve-held" tone="primary" icon={icons.approve} label="Release" disabled={busy} onPress={() => decide(review, "approve")} />
            <Button testID="reject-held" tone="outline" icon={icons.deny} label="Reject" disabled={busy} onPress={() => decide(review, "reject")} />
          </Buttons>
        </>
      )}
      {item.sender && <Text className="text-xs text-muted-foreground">From {senderName(item.sender)}</Text>}
    </View>
  )
}

function ItemRow({ item, busy, run }: { item: InboxItem; busy: boolean; run: Run }) {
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
        <Buttons>
          <Button testID="retry-work" tone="primary" icon={icons.retry} label="Retry" disabled={busy} onPress={() => review(work, "retry")} />
          <Button testID="cancel-work" tone="outline" icon={icons.stop} label="Cancel" disabled={busy} onPress={() => review(work, "cancel")} />
        </Buttons>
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
  const [said, setSaid] = useState<Said>(null)
  const focused = useIsFocused()
  const foreground = useForeground()
  const shown = focused && foreground
  useEffect(() => {
    if (!shown) return
    void refreshInbox()
    return followInbox()
  }, [shown, followInbox, refreshInbox])
  const run: Run = (work) => {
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
  const more = listing?.kind === "listed" && listing.next !== null && <Button testID="inbox-more" tone="outline" label={SHOW_MORE} onPress={() => void moreInbox()} />
  return (
    <SectionScroll sections={listing?.kind !== "listed" ? [] : [
      ...groups.map((section, index) => ({ key: section.kind, title: section.title, body: <>
        {section.items.map((item) =>
          item.commission ? <CommissionRow key={itemKey(item)} commission={item.commission} busy={busy} run={run} said={said} dismissible={item.kind === "commission_failed"} /> : <ItemRow key={itemKey(item)} item={item} busy={busy} run={run} />
        )}
        {section.unlisted && <Text testID={`inbox-unlisted-${section.kind}`} className="text-sm text-muted-foreground">{section.unlisted}</Text>}
        {index === groups.length - 1 && more}
      </> })),
      { key: "commissions", title: COMMISSIONS, body: <>
        {commissions === null && <Button testID="show-commissions" tone="outline" icon={icons.down} label={SHOW_COMMISSIONS} onPress={() => void refreshCommissions()} />}
        {commissions?.items.length === 0 && <EmptyState icon={icons.inbox} text={NO_COMMISSIONS} />}
        {commissions?.items.map((commission) => <CommissionRow key={commission.id} commission={commission} busy={busy} run={run} said={said} />)}
        {commissions?.next != null && <Button testID="commissions-more" tone="outline" label={SHOW_MORE} onPress={() => void moreCommissions()} />}
      </> },
    ]}>
      {error && <Notice tone="danger" text={error} />}
      {said && <Notice testID="inbox-said" tone={said.failed ? "danger" : "success"} text={said.text} />}
      {listing === null && !error && <View className="flex-row items-center gap-2"><ActivityIndicator /><Text className="text-muted-foreground">{READING_INBOX}</Text></View>}
      {listing?.kind === "unavailable" && <EmptyState testID="inbox-unavailable" icon={icons.inbox} text={MESSAGING_UNAVAILABLE} />}
      {listing?.kind === "listed" && listing.items.length === 0 && <EmptyState testID="inbox-none" icon={icons.inbox} text={EMPTY_INBOX} />}
      {!groups.length && more}
    </SectionScroll>
  )
}
