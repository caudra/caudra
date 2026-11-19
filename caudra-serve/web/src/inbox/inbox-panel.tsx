import { useEffect, useState } from "react"

import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { Textarea } from "#web/components/ui/textarea"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { formatTime, type PanelSheet } from "#web/devices/devices-panel"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { InboxRefused, SCREENING_LABELS, STALE_REVIEW, type CommissionAction, type CommissionView, type Decision, type HeldReview, type InboxItem, type PausedWork, type WorkAction } from "@/inbox/api"
import { awaitsApproval, cancellable, COMMISSION_DECIDED, COMMISSION_DISMISSED, EMPTY_INBOX, guidable, HELD_DECIDED, itemKey, latestNote, MESSAGING_OFF, NO_COMMISSIONS, NO_PAUSED_WORK, WORK_REVIEWED, parties, recipient, sections, senderKind, senderName, STATE_LABELS, watchable, why } from "@/inbox/model"
import { failureText, useApp, type AppState } from "@/store"
import { CommissionGuide } from "#web/watch/commission-guide"
import { relativeTime } from "#web/workbench/source-control/graph/format"

export const INBOX_DETAIL = "Messages to your persistent agents that wait for your review or did not arrive, agents that wait for your approval, the commissions agents request of each other and those that failed, and group work paused for you to retry or cancel."
const AWAITING_APPROVAL = "Awaiting your approval"
const ASKING: Record<Exclude<CommissionAction, "approve">, { title: string; detail: string; confirm: string }> = {
  reject: { title: "Reject commission", detail: "The request is declined, and its requester reads your reason.", confirm: "Reject" },
  cancel: { title: "Cancel commission", detail: "Work on it stops at once, and its requester reads your reason.", confirm: "Cancel commission" },
}
type InboxFilter = "everything" | "commissions" | "work"
const FILTERS: Record<InboxFilter, string> = { everything: "Everything", commissions: "Commissions", work: "Paused work" }
const isFilter = (value: string): value is InboxFilter => Object.hasOwn(FILTERS, value)

/** The sessions that wait for their owner now, as one key that changes when they do. */
function blockedSessions(state: AppState): string {
  return Object.values(state.statuses)
    .filter((status) => typeof status.state === "object" && status.state !== null)
    .map((status) => status.session)
    .sort()
    .join(" ")
}

/**
 * Reviews the held message `item` on the machine holding it, then hands it the owner's decision.
 * It lives beside the list, so it stays open to say what happened once the decided item leaves.
 */
function ReviewHeld({ item, onClose }: { item: InboxItem | null; onClose: () => void }) {
  const reviewHeld = useApp((state) => state.reviewHeld)
  const decideHeld = useApp((state) => state.decideHeld)
  const refresh = useApp((state) => state.refresh)
  const [review, setReview] = useState<HeldReview | null>(null)
  const [busy, setBusy] = useState(false)
  const [said, setSaid] = useState<string | null>(null)
  const returnFocus = useFocusReturn(item !== null)
  const row = item?.row ?? null
  const load = async (row: number) => {
    setReview(null)
    try {
      setReview(await reviewHeld(row))
    } catch (error) {
      setSaid(failureText(error, refresh))
    }
  }
  useEffect(() => {
    setSaid(null)
    setReview(null)
    if (row !== null) void load(row)
  }, [row])
  const openChange = (next: boolean) => {
    if (!next && !busy) onClose()
  }
  const decide = async (decision: Decision) => {
    if (review === null || row === null) return
    setBusy(true)
    setSaid(null)
    try {
      await decideHeld(row, review, decision)
      setSaid(HELD_DECIDED[decision])
      setReview(null)
    } catch (error) {
      setSaid(failureText(error, refresh))
      if (error instanceof InboxRefused && error.reason === STALE_REVIEW) await load(row)
    } finally {
      setBusy(false)
    }
  }
  return (
    <Dialog open={item !== null} onOpenChange={openChange}>
      <DialogContent className="sm:max-w-lg" showCloseButton={!busy} onCloseAutoFocus={returnFocus}>
        <DialogHeader>
          <DialogTitle>Review message</DialogTitle>
          <DialogDescription>The machine holding it decides with its own inbound policy.</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3 text-sm">
          {review && item && (
            <>
              <dl className="grid grid-cols-[auto_1fr] gap-x-3 text-xs">
                <dt className="text-muted-foreground">From</dt>
                <dd className="break-all">{item.sender ? senderName(item.sender) : review.summary.sender_name}</dd>
                <dt className="text-muted-foreground">To</dt>
                <dd className="break-all">{recipient(item)}</dd>
                <dt className="text-muted-foreground">Held because</dt>
                <dd>{review.summary.reason}</dd>
                {review.summary.screening && (
                  <>
                    <dt className="text-muted-foreground">Screening</dt>
                    <dd className="break-words" data-testid="held-screening">
                      {[SCREENING_LABELS[review.summary.screening.kind], ...review.summary.screening.details].join(" · ")}
                    </dd>
                  </>
                )}
              </dl>
              <p className="max-h-80 overflow-auto rounded-md border bg-muted/30 p-2 whitespace-pre-wrap break-words" data-testid="held-text">
                {review.text}
              </p>
            </>
          )}
          {said && (
            <p role="status" className="text-sm" data-testid="review-said">
              {said}
            </p>
          )}
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" disabled={busy || review === null} onClick={() => void decide("reject")} data-testid="reject-held">
            Reject
          </Button>
          <Button disabled={busy || review === null} onClick={() => void decide("approve")} data-testid="approve-held">
            Approve
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

export type Asked = { commission: CommissionView; action: Exclude<CommissionAction, "approve"> }

/** Asks why the owner rejects or cancels a commission, which its requester reads. */
export function AskReason({ asked, busy, onDecide, onClose }: { asked: Asked | null; busy: boolean; onDecide: (reason: string) => void; onClose: () => void }) {
  const [reason, setReason] = useState("")
  const returnFocus = useFocusReturn(asked !== null)
  useEffect(() => setReason(""), [asked])
  const asking = asked ? ASKING[asked.action] : null
  return (
    <Dialog open={asked !== null} onOpenChange={(next) => !next && !busy && onClose()}>
      <DialogContent className="sm:max-w-lg" showCloseButton={!busy} onCloseAutoFocus={returnFocus}>
        <DialogHeader>
          <DialogTitle>{asking?.title}</DialogTitle>
          <DialogDescription>{asking?.detail}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <Textarea aria-label="Reason" placeholder="Why" value={reason} disabled={busy} onChange={(event) => setReason(event.target.value)} data-testid="commission-reason" />
        </DialogBody>
        <DialogFooter>
          <Button disabled={busy || reason.trim() === ""} onClick={() => onDecide(reason.trim())} data-testid="confirm-commission">
            {asking?.confirm}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

type CommissionActions = { busy: boolean; onAct: (commission: CommissionView, action: CommissionAction) => void; onDismiss?: (commission: CommissionView) => void }

function CommissionCard({ commission, now, busy, onAct, onDismiss }: { commission: CommissionView; now: number } & CommissionActions) {
  const watchCommission = useApp((state) => state.watchCommission)
  const [guiding, setGuiding] = useState(false)
  const awaiting = awaitsApproval(commission)
  const note = latestNote(commission)
  const guideShown = guiding && guidable(commission)
  return (
    <li className="flex flex-col gap-1 rounded-lg border p-3" data-testid="commission-item" data-state={commission.state}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium break-all" data-testid="commission-parties">
          {parties(commission)}
        </span>
        <Badge variant="secondary">{STATE_LABELS[commission.state]}</Badge>
        {awaiting && <Badge variant="outline">{AWAITING_APPROVAL}</Badge>}
        <span className="text-xs text-muted-foreground" title={formatTime(commission.created_ms)}>
          {relativeTime(commission.created_ms / 1000, now)}
        </span>
      </div>
      {commission.text && <p className="line-clamp-3 text-sm break-words whitespace-pre-wrap">{commission.text}</p>}
      {commission.deadline_ms !== null && (
        <p className="text-xs text-muted-foreground" data-testid="commission-deadline">
          Due {formatTime(commission.deadline_ms)}
        </p>
      )}
      {note && <p className="text-xs text-muted-foreground break-words" data-testid="commission-note">{note}</p>}
      {(awaiting || cancellable(commission) || watchable(commission) || onDismiss) && (
        <div className="flex flex-wrap gap-2">
          {watchable(commission) && (
            <Button size="sm" variant="outline" onClick={() => watchCommission(commission.id)} data-testid="watch-commission">
              Watch
            </Button>
          )}
          {guidable(commission) && (
            <Button size="sm" variant="outline" aria-expanded={guideShown} onClick={() => setGuiding(!guiding)} data-testid="guide-commission">
              Guide
            </Button>
          )}
          {awaiting && (
            <Button size="sm" disabled={busy} onClick={() => onAct(commission, "approve")} data-testid="approve-commission">
              Approve
            </Button>
          )}
          {awaiting && (
            <Button size="sm" variant="outline" disabled={busy} onClick={() => onAct(commission, "reject")} data-testid="reject-commission">
              Reject
            </Button>
          )}
          {cancellable(commission) && (
            <Button size="sm" variant="outline" disabled={busy} onClick={() => onAct(commission, "cancel")} data-testid="cancel-commission">
              Cancel
            </Button>
          )}
          {onDismiss && (
            <Button size="sm" variant="outline" disabled={busy} onClick={() => onDismiss(commission)} data-testid="dismiss-commission">
              Dismiss
            </Button>
          )}
        </div>
      )}
      {guideShown && <CommissionGuide commission={commission} />}
    </li>
  )
}

type ItemActions = { busy: boolean; onReview: (item: InboxItem) => void; onWork: (work: PausedWork, action: WorkAction) => void }

function ItemCard({ item, now, busy, onReview, onWork }: { item: InboxItem; now: number } & ItemActions) {
  const work = item.work
  const kind = item.sender ? senderKind(item.sender) : null
  const reason = why(item)
  return (
    <li className="flex flex-col gap-1 rounded-lg border p-3" data-testid="inbox-item" data-kind={item.kind}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium break-all" data-testid="inbox-recipient">
          {recipient(item)}
        </span>
        <span className="text-xs text-muted-foreground" title={formatTime(item.created_ms)}>
          {relativeTime(item.created_ms / 1000, now)}
        </span>
      </div>
      {item.sender && (
        <div className="flex flex-wrap items-center gap-2 text-xs" data-testid="inbox-sender">
          <span className="break-all">From {senderName(item.sender)}</span>
          {kind && <Badge variant="secondary">{kind}</Badge>}
          {item.sender.sender_machine && <Badge variant="outline">{item.sender.sender_machine.label}</Badge>}
        </div>
      )}
      {item.sender && <p className="line-clamp-3 text-sm break-words whitespace-pre-wrap">{item.sender.text}</p>}
      {reason && (
        <p className="text-xs text-muted-foreground" data-testid="inbox-reason">
          {reason}
        </p>
      )}
      {item.kind === "held" && item.row !== null && (
        <div className="flex gap-2">
          <Button size="sm" variant="outline" onClick={() => onReview(item)} data-testid="review-held">
            Review
          </Button>
        </div>
      )}
      {work && (
        <div className="flex gap-2">
          <Button size="sm" disabled={busy} onClick={() => onWork(work, "retry")} data-testid="retry-work">
            Retry
          </Button>
          <Button size="sm" variant="outline" disabled={busy} onClick={() => onWork(work, "cancel")} data-testid="cancel-work">
            Cancel
          </Button>
        </div>
      )}
    </li>
  )
}

export function InboxList() {
  const listing = useApp((state) => state.inboxListing)
  const commissions = useApp((state) => state.commissionListing)
  const error = useApp((state) => state.inboxError)
  const more = useApp((state) => state.moreInbox)
  const moreCommissions = useApp((state) => state.moreCommissions)
  const refreshCommissions = useApp((state) => state.refreshCommissions)
  const decideCommission = useApp((state) => state.decideCommission)
  const reviewWork = useApp((state) => state.reviewWork)
  const dismissCommission = useApp((state) => state.dismissCommission)
  const refresh = useApp((state) => state.refresh)
  const [reviewing, setReviewing] = useState<InboxItem | null>(null)
  const [filter, setFilter] = useState<InboxFilter>("everything")
  const [asked, setAsked] = useState<Asked | null>(null)
  const [busy, setBusy] = useState(false)
  const [said, setSaid] = useState<string | null>(null)
  const now = Date.now()
  const choose = (value: string) => {
    if (!isFilter(value)) return
    setFilter(value)
    setSaid(null)
    if (value === "commissions") void refreshCommissions()
  }
  const decide = async (commission: CommissionView, action: CommissionAction, reason?: string) => {
    setBusy(true)
    setSaid(null)
    try {
      await decideCommission(commission, action, reason)
      setSaid(COMMISSION_DECIDED[action])
      setAsked(null)
    } catch (error) {
      setSaid(failureText(error, refresh))
    } finally {
      setBusy(false)
    }
  }
  const work = async (paused: PausedWork, action: WorkAction) => {
    setBusy(true)
    setSaid(null)
    try {
      await reviewWork(paused, action)
      setSaid(WORK_REVIEWED[action])
    } catch (error) {
      setSaid(failureText(error, refresh))
    } finally {
      setBusy(false)
    }
  }
  const dismiss = async (commission: CommissionView) => {
    setBusy(true)
    setSaid(null)
    try {
      await dismissCommission(commission)
      setSaid(COMMISSION_DISMISSED)
    } catch (error) {
      setSaid(failureText(error, refresh))
    } finally {
      setBusy(false)
    }
  }
  const act = (commission: CommissionView, action: CommissionAction) => {
    if (action === "approve") void decide(commission, action)
    else setAsked({ commission, action })
  }
  const commissionCard = (commission: CommissionView, dismissible = false) => (
    <CommissionCard key={commission.id} commission={commission} now={now} busy={busy} onAct={act} onDismiss={dismissible ? (failed) => void dismiss(failed) : undefined} />
  )
  const shown = listing?.kind === "listed" ? sections(listing.items, listing.more).filter((section) => filter === "everything" || section.kind === "work_review") : []
  return (
    <SheetBody className="flex flex-col gap-4">
      {listing?.kind === "listed" && (
        <ToggleGroup type="single" aria-label="Show" variant="outline" spacing={0} value={filter} onValueChange={choose} className="self-start">
          {Object.entries(FILTERS).map(([value, label]) => (
            <ToggleGroupItem key={value} value={value} className="px-3 text-muted-foreground data-[state=on]:bg-foreground/15 data-[state=on]:text-foreground" data-testid={`inbox-filter-${value}`}>
              {label}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
      )}
      {error && (
        <p role="alert" className="text-xs text-destructive" data-testid="inbox-error">
          {error}
        </p>
      )}
      {said && (
        <p role="status" className="text-sm" data-testid="commission-said">
          {said}
        </p>
      )}
      {listing?.kind === "off" && <p className="text-muted-foreground">{MESSAGING_OFF}</p>}
      {filter === "everything" && listing?.kind === "listed" && listing.items.length === 0 && <p className="text-muted-foreground">{EMPTY_INBOX}</p>}
      {filter === "work" && listing?.kind === "listed" && shown.length === 0 && <p className="text-muted-foreground">{NO_PAUSED_WORK}</p>}
      {filter !== "commissions" &&
        shown.map((section) => (
          <section key={section.kind} className="flex flex-col gap-2" data-testid="inbox-section" data-kind={section.kind}>
            <h3 className="text-sm font-medium">{section.title}</h3>
            <ul className="flex flex-col gap-2">
              {section.items.map((item) =>
                item.commission ? commissionCard(item.commission, item.kind === "commission_failed") : <ItemCard key={itemKey(item)} item={item} now={now} busy={busy} onReview={setReviewing} onWork={(paused, action) => void work(paused, action)} />,
              )}
            </ul>
            {section.unlisted && (
              <p className="text-xs text-muted-foreground" data-testid="inbox-unlisted">
                {section.unlisted}
              </p>
            )}
          </section>
        ))}
      {filter === "everything" && listing?.kind === "listed" && listing.next !== null && (
        <Button size="sm" variant="outline" className="self-start" onClick={() => void more()} data-testid="inbox-more">
          Show more
        </Button>
      )}
      {filter === "commissions" && commissions?.items.length === 0 && <p className="text-muted-foreground">{NO_COMMISSIONS}</p>}
      {filter === "commissions" && commissions && commissions.items.length > 0 && (
        <ul className="flex flex-col gap-2" data-testid="commission-list">
          {commissions.items.map((commission) => commissionCard(commission))}
        </ul>
      )}
      {filter === "commissions" && commissions?.next != null && (
        <Button size="sm" variant="outline" className="self-start" onClick={() => void moreCommissions()} data-testid="commissions-more">
          Show more
        </Button>
      )}
      <ReviewHeld item={reviewing} onClose={() => setReviewing(null)} />
      <AskReason asked={asked} busy={busy} onDecide={(reason) => asked && void decide(asked.commission, asked.action, reason)} onClose={() => setAsked(null)} />
    </SheetBody>
  )
}

/** The mail waiting on the hub's owner, read fresh as it opens and again as the hub says it changed. */
export function InboxPanel({ open, onOpenChange, onCloseAutoFocus }: PanelSheet) {
  const refresh = useApp((state) => state.refreshInbox)
  const follow = useApp((state) => state.followInbox)
  const blocked = useApp(blockedSessions)
  useEffect(() => {
    if (open) return follow()
  }, [open, follow])
  useEffect(() => {
    if (open) void refresh()
  }, [open, refresh, blocked])
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent className="sm:max-w-lg" onCloseAutoFocus={onCloseAutoFocus}>
        <SheetHeader>
          <SheetTitle>Inbox</SheetTitle>
          <SheetDescription>{INBOX_DETAIL}</SheetDescription>
        </SheetHeader>
        <InboxList />
      </SheetContent>
    </Sheet>
  )
}
