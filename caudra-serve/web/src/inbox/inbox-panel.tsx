import { useEffect, useState } from "react"

import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet"
import { formatTime, type PanelSheet } from "@/devices/devices-panel"
import { useFocusReturn } from "@/hooks/use-focus-return"
import { InboxRefused, STALE_REVIEW, type Decision, type HeldReview, type InboxItem } from "@/inbox/api"
import { itemKey, recipient, sections, senderKind, senderName, why } from "@/inbox/model"
import { failureText, useApp, type AppState } from "@/store"
import { relativeTime } from "@/workbench/source-control/graph/format"

export const INBOX_DETAIL = "Messages to your persistent agents that wait for your review or did not arrive, and agents that wait for your approval."
export const EMPTY_INBOX = "Nothing waits on you."
export const MESSAGING_OFF = "This hub routes no messages, so it has no inbox. Turn on cross-session messaging to use it."
const DECIDED: Record<Decision, string> = { approve: "Approved.", reject: "Rejected." }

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
      setSaid(DECIDED[decision])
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

function ItemCard({ item, now, onReview }: { item: InboxItem; now: number; onReview: (item: InboxItem) => void }) {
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
    </li>
  )
}

export function InboxList() {
  const listing = useApp((state) => state.inboxListing)
  const error = useApp((state) => state.inboxError)
  const more = useApp((state) => state.moreInbox)
  const [reviewing, setReviewing] = useState<InboxItem | null>(null)
  const now = Date.now()
  return (
    <SheetBody className="flex flex-col gap-4">
      {error && (
        <p role="alert" className="text-xs text-destructive" data-testid="inbox-error">
          {error}
        </p>
      )}
      {listing?.kind === "off" && <p className="text-muted-foreground">{MESSAGING_OFF}</p>}
      {listing?.kind === "listed" && listing.items.length === 0 && <p className="text-muted-foreground">{EMPTY_INBOX}</p>}
      {listing?.kind === "listed" &&
        sections(listing.items).map((section) => (
          <section key={section.kind} className="flex flex-col gap-2" data-testid="inbox-section" data-kind={section.kind}>
            <h3 className="text-sm font-medium">{section.title}</h3>
            <ul className="flex flex-col gap-2">
              {section.items.map((item) => (
                <ItemCard key={itemKey(item)} item={item} now={now} onReview={setReviewing} />
              ))}
            </ul>
          </section>
        ))}
      {listing?.kind === "listed" && listing.next !== null && (
        <Button size="sm" variant="outline" className="self-start" onClick={() => void more()} data-testid="inbox-more">
          Show more
        </Button>
      )}
      <ReviewHeld item={reviewing} onClose={() => setReviewing(null)} />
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
